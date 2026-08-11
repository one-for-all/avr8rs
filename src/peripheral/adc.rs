//! The 10-bit analog-to-digital converter (datasheet section 24).
//!
//! Only what a sketch actually drives is modelled: a single conversion started
//! by writing ADSC, and free-running mode. The remaining auto-trigger sources
//! (ADTS != 0: the analog comparator, the external interrupt, the timers) are
//! not wired up -- they would need the triggering peripheral to call in here.
//!
//! The analog side is a plain voltage per channel rather than a noise model, so
//! a conversion is deterministic and repeatable. Pins nothing is wired to read
//! 0 V, not the noise a floating input picks up on a real board.

use std::collections::HashMap;

use crate::{
    Float,
    atmega328p::{ATMega328P, PeripheralMemoryWriteHook},
    clock::AVRClockEventType,
    cpu::CPU,
    interrupt::AVRInterruptConfig,
    ternary,
};

// ADCSRA
const ADPS_MASK: u8 = 0b111; // Prescaler Select
const ADIE: u8 = 1 << 3; // Conversion Complete Interrupt Enable
const ADIF: u8 = 1 << 4; // Conversion Complete Interrupt Flag
const ADATE: u8 = 1 << 5; // Auto Trigger Enable
const ADSC: u8 = 1 << 6; // Start Conversion
const ADEN: u8 = 1 << 7; // Enable

// ADCSRB
const ADTS_MASK: u8 = 0b111; // Auto Trigger Source

// ADMUX
const MUX_MASK: u8 = 0b1111; // Analog Channel Selection
const ADLAR: u8 = 1 << 5; // Left Adjust Result
const REFS_SHIFT: u8 = 6; // Reference Selection

/// A conversion takes 13 ADC clock cycles, and the first one after the ADC is
/// enabled takes 25 while the analog circuitry initialises.
const CONVERSION_CLOCKS: u64 = 13;
const FIRST_CONVERSION_CLOCKS: u64 = 25;

/// The internal bandgap reference, nominally 1.1 V.
const BANDGAP_VOLTAGE: Float = 1.1;

pub const NUM_ADC_CHANNELS: usize = 8;

pub struct AVRADCConfig {
    adc_interrupt: u8,

    ADMUX: u8,
    ADCSRA: u8,
    ADCSRB: u8,
    ADCL: u8,
    ADCH: u8,
}

pub const ADC_CONFIG: AVRADCConfig = AVRADCConfig {
    adc_interrupt: 0x2a,
    ADMUX: 0x7c,
    ADCSRA: 0x7a,
    ADCSRB: 0x7b,
    ADCL: 0x78,
    ADCH: 0x79,
};

pub struct AVRADC {
    pub config: AVRADCConfig,
    adc_complete: AVRInterruptConfig,

    /// Voltage on ADC0..ADC7, in volts, as a device wired to the pin drives it.
    pub channel_values: [Float; NUM_ADC_CHANNELS],

    /// AVcc, in volts -- the reference REFS=01 selects, and the supply the
    /// board runs on.
    pub reference_voltage: Float,

    /// The voltage on the AREF pin, used by REFS=00.
    pub aref_voltage: Float,

    /// Whether a conversion is in flight. ADSC reads back as 1 for as long as
    /// it is, and a further write of ADSC while it is does nothing.
    converting: bool,

    /// Cleared once the extended first conversion after enabling has run.
    first_conversion: bool,
}

impl AVRADC {
    pub fn new(config: AVRADCConfig) -> Self {
        let adc_complete = AVRInterruptConfig {
            address: config.adc_interrupt,
            flag_register: config.ADCSRA as u16,
            flag_mask: ADIF,
            enable_register: config.ADCSRA as u16,
            enable_mask: ADIE,
            inverse_flag: false,
            constant: false,
        };
        Self {
            config,
            adc_complete,
            channel_values: [0.; NUM_ADC_CHANNELS],
            reference_voltage: 5.,
            aref_voltage: 5.,
            converting: false,
            first_conversion: true,
        }
    }

    pub fn add_hooks(&self, write_hooks: &mut HashMap<u16, PeripheralMemoryWriteHook>) {
        self.add_ADCSRA_write_hook(write_hooks);
    }

    pub fn add_ADCSRA_write_hook(&self, write_hooks: &mut HashMap<u16, PeripheralMemoryWriteHook>) {
        write_hooks.insert(
            self.config.ADCSRA as u16,
            Box::new(|atmega, value, old, addr, _| {
                // ADIF is cleared by writing a *one* to it, so the usual
                // `ADCSRA |= (1 << ADSC)` read-modify-write clears a flag that
                // was set -- on the chip as much as here.
                let adif = ternary!(value & ADIF, 0, old & ADIF);
                let mut stored = (value & !ADIF) | adif;
                let converting = atmega.adc.converting;

                if value & ADEN == 0 {
                    // Turning the ADC off abandons a conversion in progress.
                    atmega.adc.converting = false;
                    atmega.adc.first_conversion = true;
                    atmega.cpu.clear_clock_event(AVRClockEventType::ADC);
                    stored &= !ADSC;
                } else if converting {
                    // Hardware holds ADSC high until the conversion finishes,
                    // whatever the program writes to it meanwhile.
                    stored |= ADSC;
                } else if value & ADSC != 0 {
                    atmega.adc.start_conversion(&mut atmega.cpu, stored);
                }

                atmega.cpu.set_data(addr, stored);
                atmega
                    .cpu
                    .clear_interrupt_by_flag(&atmega.adc.adc_complete, value);
                atmega
                    .cpu
                    .update_interrupt_enable(atmega.adc.adc_complete, stored);
                true
            }),
        );
    }

    /// The CPU cycles the conversion selected by `adcsra` will take: 13 (or 25)
    /// ADC clocks, each of them `prescaler` CPU cycles long.
    fn conversion_cycles(&self, adcsra: u8) -> u64 {
        let adps = adcsra & ADPS_MASK;
        // ADPS = 0 and ADPS = 1 both select a division factor of 2.
        let prescaler = 1u64 << adps.max(1);
        let clocks = ternary!(
            self.first_conversion as u8,
            FIRST_CONVERSION_CLOCKS,
            CONVERSION_CLOCKS
        );
        clocks * prescaler
    }

    fn start_conversion(&mut self, cpu: &mut CPU, adcsra: u8) {
        self.converting = true;
        cpu.add_clock_event(
            Box::new(|atmega, _, _, _| atmega.complete_conversion()),
            self.conversion_cycles(adcsra),
            AVRClockEventType::ADC,
        );
    }

    /// The 10-bit result of sampling the channel `admux` selects against the
    /// reference it selects.
    fn sample(&self, admux: u8) -> u16 {
        let vref = match (admux >> REFS_SHIFT) & 0b11 {
            0b00 => self.aref_voltage,
            0b01 => self.reference_voltage,
            // 0b10 is reserved; 0b11 is the internal 1.1V reference.
            _ => BANDGAP_VOLTAGE,
        };
        let vin = match admux & MUX_MASK {
            channel @ 0..=7 => self.channel_values[channel as usize],
            // MUX = 1000 is the on-chip temperature sensor, which is not
            // modelled; 1110 is the bandgap and 1111 is ground.
            0b1110 => BANDGAP_VOLTAGE,
            _ => 0.,
        };
        if vref <= 0. {
            return 0;
        }
        ((vin / vref) * 1024.).clamp(0., 1023.) as u16
    }
}

impl ATMega328P {
    /// Ends the conversion in flight: latch the result, drop ADSC and raise
    /// ADIF.
    fn complete_conversion(&mut self) {
        let admux = self.cpu.data[self.adc.config.ADMUX as usize];
        let result = self.adc.sample(admux);

        // ADLAR shifts the 10 bits up to the top of the 16-bit pair.
        let result = ternary!(admux & ADLAR, result << 6, result);
        let config = &self.adc.config;
        // The datasheet's read-ADCL-locks-ADCH interlock is not modelled: with
        // only one conversion in flight at a time, nothing can overwrite the
        // pair between the two reads anyway.
        self.cpu.data[config.ADCL as usize] = (result & 0xff) as u8;
        self.cpu.data[config.ADCH as usize] = (result >> 8) as u8;

        let adcsra_addr = config.ADCSRA as usize;
        self.cpu.data[adcsra_addr] &= !ADSC;
        self.adc.converting = false;
        self.adc.first_conversion = false;

        // Raises ADIF, so nothing below may write a value of ADCSRA read
        // before this point.
        self.cpu.set_interrupt_flag(self.adc.adc_complete);

        // Free running: the conversion completing is itself the trigger, so the
        // next one starts straight away. Other trigger sources are not wired up.
        let adcsra = self.cpu.data[adcsra_addr];
        let adts = self.cpu.data[self.adc.config.ADCSRB as usize] & ADTS_MASK;
        if adcsra & ADATE != 0 && adts == 0 {
            self.cpu.data[adcsra_addr] = adcsra | ADSC;
            self.adc.start_conversion(&mut self.cpu, adcsra);
        }
    }

    /// Drive `volts` onto one of the ADC0..ADC7 inputs, as a sensor wired to
    /// the pin would.
    pub fn set_adc_channel(&mut self, channel: usize, volts: Float) {
        self.adc.channel_values[channel] = volts;
    }
}

#[cfg(test)]
mod adc_tests {
    use crate::{
        atmega328p::{ATMega328P, DEFAULT_FREQ},
        peripheral::adc::{ADC_CONFIG, ADEN, ADIE, ADIF, ADLAR, ADSC, ADATE},
    };

    /// Runs the chip until the conversion in flight has been latched, or gives
    /// up -- `tick` is what fires the clock event, and nothing else has to run.
    fn run_conversion(atmega: &mut ATMega328P) {
        for _ in 0..500 {
            atmega.cpu.cycles += 16;
            atmega.tick(None);
            if atmega.cpu.data[ADC_CONFIG.ADCSRA as usize] & ADSC == 0 {
                return;
            }
        }
        panic!("conversion never completed");
    }

    /// Waits for a conversion to raise ADIF, and clears it ready for the next.
    /// Free-running mode leaves ADSC set throughout, so the flag is the only
    /// thing that marks one conversion off from the next.
    fn run_until_ADIF(atmega: &mut ATMega328P) {
        for _ in 0..500 {
            atmega.cpu.cycles += 16;
            atmega.tick(None);
            if atmega.cpu.data[ADC_CONFIG.ADCSRA as usize] & ADIF != 0 {
                atmega.cpu.data[ADC_CONFIG.ADCSRA as usize] &= !ADIF;
                return;
            }
        }
        panic!("conversion never completed");
    }

    fn read_result(atmega: &mut ATMega328P) -> u16 {
        let low = atmega.read_data(ADC_CONFIG.ADCL as u16) as u16;
        let high = atmega.read_data(ADC_CONFIG.ADCH as u16) as u16;
        low | (high << 8)
    }

    /// Half the reference on a channel reads back as half of full scale.
    #[test]
    fn single_conversion() {
        // Arrange
        let mut atmega = ATMega328P::new("", DEFAULT_FREQ);
        atmega.set_adc_channel(0, 2.5);

        // Act
        atmega.write_data(ADC_CONFIG.ADMUX as u16, 0x40); // AVcc, channel 0
        atmega.write_data(ADC_CONFIG.ADCSRA as u16, ADEN | ADSC | 0b111);
        run_conversion(&mut atmega);

        // Assert
        assert_eq!(read_result(&mut atmega), 512);
        assert_ne!(atmega.cpu.data[ADC_CONFIG.ADCSRA as usize] & ADIF, 0);
    }

    /// ADSC reads back as 1 until the conversion finishes -- the bit the
    /// Arduino core's `analogRead` spins on.
    #[test]
    fn ADSC_clears_only_when_the_conversion_is_done() {
        // Arrange
        let mut atmega = ATMega328P::new("", DEFAULT_FREQ);
        atmega.write_data(ADC_CONFIG.ADMUX as u16, 0x40);

        // Act
        atmega.write_data(ADC_CONFIG.ADCSRA as u16, ADEN | ADSC | 0b111);
        // A prescaler of 128 makes the first conversion 25 * 128 cycles long.
        atmega.cpu.cycles += 25 * 128 - 2;
        atmega.tick(None);
        let mid = atmega.read_data(ADC_CONFIG.ADCSRA as u16) & ADSC;
        atmega.cpu.cycles += 4;
        atmega.tick(None);
        let after = atmega.read_data(ADC_CONFIG.ADCSRA as u16) & ADSC;

        // Assert
        assert_eq!(mid, ADSC);
        assert_eq!(after, 0);
    }

    /// A conversion after the first is 13 ADC clocks, not 25.
    #[test]
    fn later_conversions_are_shorter() {
        // Arrange
        let mut atmega = ATMega328P::new("", DEFAULT_FREQ);
        atmega.write_data(ADC_CONFIG.ADMUX as u16, 0x40);
        atmega.write_data(ADC_CONFIG.ADCSRA as u16, ADEN | ADSC | 0b111);
        run_conversion(&mut atmega);

        // Act
        let start = atmega.cpu.cycles;
        atmega.write_data(ADC_CONFIG.ADCSRA as u16, ADEN | ADSC | 0b111);
        run_conversion(&mut atmega);

        // Assert: 13 * 128 = 1664 cycles, found within one 16-cycle step of it
        assert!(atmega.cpu.cycles - start >= 13 * 128);
        assert!(atmega.cpu.cycles - start < 13 * 128 + 16);
    }

    /// ADLAR pushes the 10 bits up against the top of ADCH.
    #[test]
    fn left_adjusted_result() {
        // Arrange
        let mut atmega = ATMega328P::new("", DEFAULT_FREQ);
        atmega.set_adc_channel(3, 5.);

        // Act
        atmega.write_data(ADC_CONFIG.ADMUX as u16, 0x40 | ADLAR | 3);
        atmega.write_data(ADC_CONFIG.ADCSRA as u16, ADEN | ADSC | 0b111);
        run_conversion(&mut atmega);

        // Assert: full scale is 1023, left adjusted to 1023 << 6
        assert_eq!(read_result(&mut atmega), 1023 << 6);
        assert_eq!(atmega.cpu.data[ADC_CONFIG.ADCH as usize], 0xff);
    }

    /// The conversion-complete interrupt runs the handler at 0x2a.
    #[test]
    fn conversion_complete_interrupt() {
        // Arrange
        let mut atmega = ATMega328P::new("", DEFAULT_FREQ);
        atmega.set_adc_channel(0, 5.);
        atmega.cpu.data[95] |= 0x80; // SREG.I

        // Act
        atmega.write_data(ADC_CONFIG.ADMUX as u16, 0x40);
        atmega.write_data(ADC_CONFIG.ADCSRA as u16, ADEN | ADSC | ADIE | 0b111);
        run_conversion(&mut atmega);
        atmega.tick(None);

        // Assert
        assert_eq!(atmega.cpu.pc, ADC_CONFIG.adc_interrupt as u32);
    }

    /// In free-running mode the ADC keeps converting on its own.
    #[test]
    fn free_running_restarts_itself() {
        // Arrange
        let mut atmega = ATMega328P::new("", DEFAULT_FREQ);
        atmega.set_adc_channel(0, 5.);
        atmega.write_data(ADC_CONFIG.ADMUX as u16, 0x40);
        atmega.write_data(ADC_CONFIG.ADCSRB as u16, 0); // free running

        // Act
        atmega.write_data(ADC_CONFIG.ADCSRA as u16, ADEN | ADSC | ADATE | 0b111);
        run_until_ADIF(&mut atmega);
        let first = read_result(&mut atmega);
        atmega.set_adc_channel(0, 2.5);
        run_until_ADIF(&mut atmega);

        // Assert: the second conversion started without the program asking, and
        // ADSC stayed set across both of them
        assert_eq!(first, 1023);
        assert_eq!(read_result(&mut atmega), 512);
        assert_ne!(atmega.cpu.data[ADC_CONFIG.ADCSRA as usize] & ADSC, 0);
    }

    /// Writing a one to ADIF clears it, and with it the pending interrupt.
    #[test]
    fn ADIF_is_cleared_by_writing_one() {
        // Arrange
        let mut atmega = ATMega328P::new("", DEFAULT_FREQ);
        atmega.write_data(ADC_CONFIG.ADMUX as u16, 0x40);
        atmega.write_data(ADC_CONFIG.ADCSRA as u16, ADEN | ADSC | 0b111);
        run_conversion(&mut atmega);
        assert_ne!(atmega.cpu.data[ADC_CONFIG.ADCSRA as usize] & ADIF, 0);

        // Act
        atmega.write_data(ADC_CONFIG.ADCSRA as u16, ADEN | ADIF | 0b111);

        // Assert
        assert_eq!(atmega.cpu.data[ADC_CONFIG.ADCSRA as usize] & ADIF, 0);
    }
}
