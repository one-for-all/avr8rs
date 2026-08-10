use std::collections::HashMap;

use crate::{
    atmega328p::{ATMega328P, PeripheralMemoryReadHook, PeripheralMemoryWriteHook},
    clock::{AVRClockEventCallback, AVRClockEventType},
    cpu::CPU,
    interrupt::AVRInterruptConfig,
    ternary,
};

const CS00: u8 = 1 << 0; // Timer0 Clock Select 0
const CS01: u8 = 1 << 1; // Timer0 Clock Select 1
const CS10: u8 = 1 << 0; // Timer1 Clock Select 0
const CS11: u8 = 1 << 1; // Timer1 Clock Select 1

pub const TIMER0: usize = 0;
pub const TIMER1: usize = 1;
pub const NUM_TIMERS: usize = 2;

#[allow(non_snake_case)]
pub struct AVRTimerConfig {
    /// Counter width, 8 or 16 bits.
    pub bits: u8,

    // Interrupt vectors (word addresses)
    pub ovf_interrupt: u8,
    pub compa_interrupt: u8,

    // Register addresses.
    // For 16-bit timers, TCNT/OCRA hold the address of the low byte; the high
    // byte sits at the following address and is accessed through the timer's
    // temporary register (section 16.3 of the datasheet).
    pub TIFR: u8,
    pub TCNT: u8,
    pub OCRA: u8,
    pub TCCRA: u8,
    pub TCCRB: u8,
    pub TIMSK: u8,

    // TIFR bits
    pub TOV: u8,
    pub OCFA: u8,

    // TIMSK bits
    pub TOIE: u8,
    pub OCIEA: u8,
}

pub enum OCRUpdateMode {
    Immediate,
}

pub struct AVRTimer {
    /// Index of this timer within `ATMega328P::timers`, captured by the memory hooks.
    pub index: usize,

    pub max: u16,

    pub config: AVRTimerConfig,
    pub last_cycle: u64,

    pub ocra: u16,
    pub next_ocra: u16,

    pub ocr_update_mode: OCRUpdateMode,

    pub tcnt: u16,
    pub tcnt_next: u16,
    pub tcnt_updated: bool,

    pub update_divider: bool,
    pub divider: u16,

    pub high_byte_temp: u8, // This is the temporary register used to access 16-bit registers (section 16.3 of the datasheet)

    pub ovf: AVRInterruptConfig,
    pub ocfa: AVRInterruptConfig,
}

impl AVRTimer {
    pub fn new(config: AVRTimerConfig, index: usize) -> Self {
        let ovf = AVRInterruptConfig {
            address: config.ovf_interrupt,
            enable_register: config.TIMSK as u16,
            enable_mask: config.TOIE,
            flag_register: config.TIFR as u16,
            flag_mask: config.TOV,
            inverse_flag: false,
            constant: false,
        };
        let ocfa = AVRInterruptConfig {
            address: config.compa_interrupt,
            enable_register: config.TIMSK as u16,
            enable_mask: config.OCIEA,
            flag_register: config.TIFR as u16,
            flag_mask: config.OCFA,
            inverse_flag: false,
            constant: false,
        };
        let max = ternary!((config.bits == 16) as u8, 0xffff, 0xff);
        AVRTimer {
            index,
            max,
            config,
            last_cycle: 0,
            ocra: 0,
            next_ocra: 0,
            ocr_update_mode: OCRUpdateMode::Immediate,
            tcnt: 0,
            tcnt_next: 0,
            tcnt_updated: false,
            update_divider: false,
            divider: 0,
            high_byte_temp: 0,
            ovf,
            ocfa,
        }
    }

    /// TOP value of counter
    pub fn top(&self) -> u16 {
        // for now, assume normal / max-TOP waveform generation modes
        self.max
    }

    pub fn is_16_bit(&self) -> bool {
        self.config.bits == 16
    }

    pub fn add_hooks(
        &self,
        read_hooks: &mut HashMap<u16, PeripheralMemoryReadHook>,
        write_hooks: &mut HashMap<u16, PeripheralMemoryWriteHook>,
    ) {
        self.add_TCNT_read_hook(read_hooks);
        self.add_TCNT_write_hook(write_hooks);
        self.add_OCRA_write_hook(write_hooks);
        self.add_TCCRB_write_hook(write_hooks);
        self.add_TIMSK_write_hook(write_hooks);
        self.add_TIFR_write_hook(write_hooks);
    }

    #[allow(non_snake_case)]
    pub fn add_TCNT_read_hook(&self, read_hooks: &mut HashMap<u16, PeripheralMemoryReadHook>) {
        let index = self.index;
        read_hooks.insert(
            self.config.TCNT as u16,
            Box::new(move |atmega, addr| {
                atmega.count_timer(index, false, false);
                let tcnt = atmega.timers[index].tcnt;
                // Reading the low byte latches the high byte into the temporary register
                atmega.timers[index].high_byte_temp = (tcnt >> 8) as u8;
                let data = (tcnt & 0xff) as u8;
                atmega.cpu.set_data(addr, data);
                data
            }),
        );

        if self.is_16_bit() {
            read_hooks.insert(
                (self.config.TCNT + 1) as u16,
                Box::new(move |atmega, addr| {
                    let data = atmega.timers[index].high_byte_temp;
                    atmega.cpu.set_data(addr, data);
                    data
                }),
            );
        }
    }

    #[allow(non_snake_case)]
    pub fn add_TCNT_write_hook(&self, write_hooks: &mut HashMap<u16, PeripheralMemoryWriteHook>) {
        let index = self.index;
        write_hooks.insert(
            self.config.TCNT as u16,
            Box::new(move |atmega, value, _, _, _| {
                atmega.timers[index].tcnt_next =
                    value as u16 | (atmega.timers[index].high_byte_temp as u16) << 8;
                atmega.timers[index].tcnt_updated = true;
                atmega.cpu.update_clock_event(
                    count_event(index),
                    AVRClockEventType::Count(index),
                    0,
                );
                false
            }),
        );

        if self.is_16_bit() {
            // The high byte is buffered until the low byte is written
            write_hooks.insert(
                (self.config.TCNT + 1) as u16,
                Box::new(move |atmega, value, _, _, _| {
                    atmega.timers[index].high_byte_temp = value;
                    true
                }),
            );
        }
    }

    #[allow(non_snake_case)]
    pub fn add_OCRA_write_hook(&self, write_hooks: &mut HashMap<u16, PeripheralMemoryWriteHook>) {
        let index = self.index;
        let is_16_bit = self.is_16_bit();
        write_hooks.insert(
            self.config.OCRA as u16,
            Box::new(move |atmega, value, _, addr, _| {
                // Bring the counter up to date first, so that the new compare
                // value is matched against the counter as it is *now*.
                atmega.count_timer(index, false, false);

                let high = ternary!(is_16_bit as u8, atmega.timers[index].high_byte_temp, 0);
                let ocra = value as u16 | (high as u16) << 8;
                atmega.timers[index].next_ocra = ocra;
                match atmega.timers[index].ocr_update_mode {
                    OCRUpdateMode::Immediate => atmega.timers[index].ocra = ocra,
                }

                // keep the memory-mapped registers readable
                atmega.cpu.set_data(addr, value);
                if is_16_bit {
                    atmega.cpu.set_data(addr + 1, high);
                }
                true
            }),
        );

        if is_16_bit {
            write_hooks.insert(
                (self.config.OCRA + 1) as u16,
                Box::new(move |atmega, value, _, _, _| {
                    atmega.timers[index].high_byte_temp = value;
                    true
                }),
            );
        }
    }

    #[allow(non_snake_case)]
    pub fn add_TCCRB_write_hook(&self, write_hooks: &mut HashMap<u16, PeripheralMemoryWriteHook>) {
        let index = self.index;
        write_hooks.insert(
            self.config.TCCRB as u16,
            Box::new(move |atmega, value, _, _, _| {
                // TODO: check force compare
                let addr = atmega.timers[index].config.TCCRB as u16;
                atmega.cpu.set_data(addr, value);
                atmega.timers[index].update_divider = true;
                atmega
                    .cpu
                    .clear_clock_event(AVRClockEventType::Count(index));
                atmega
                    .cpu
                    .add_clock_event(count_event(index), 0, AVRClockEventType::Count(index));
                // TODO: update wgm config
                true
            }),
        );
    }

    #[allow(non_snake_case)]
    pub fn add_TIMSK_write_hook(&self, write_hooks: &mut HashMap<u16, PeripheralMemoryWriteHook>) {
        let index = self.index;
        write_hooks.insert(
            self.config.TIMSK as u16,
            Box::new(move |atmega, value, _, _, _| {
                let ovf = atmega.timers[index].ovf;
                let ocfa = atmega.timers[index].ocfa;
                atmega.cpu.update_interrupt_enable(ovf, value);
                atmega.cpu.update_interrupt_enable(ocfa, value);
                false
            }),
        );
    }

    #[allow(non_snake_case)]
    pub fn add_TIFR_write_hook(&self, write_hooks: &mut HashMap<u16, PeripheralMemoryWriteHook>) {
        let index = self.index;
        write_hooks.insert(
            self.config.TIFR as u16,
            Box::new(move |atmega, value, _, _, mask| {
                // Writing a one to a flag bit clears it
                let value = value & mask;
                let ovf = atmega.timers[index].ovf;
                let ocfa = atmega.timers[index].ocfa;
                atmega.cpu.clear_interrupt_by_flag(&ovf, value);
                atmega.cpu.clear_interrupt_by_flag(&ocfa, value);
                true
            }),
        );
    }

    pub fn tccrb(&self, cpu: &CPU) -> u8 {
        cpu.get_data(self.config.TCCRB as u16)
    }

    pub fn cs(&self, cpu: &CPU) -> u8 {
        self.tccrb(cpu) & 0x7
    }
}

/// The clock event that advances `timers[index]`
fn count_event(index: usize) -> AVRClockEventCallback {
    Box::new(move |atmega, _, reschedule, external| atmega.count_timer(index, reschedule, external))
}

impl ATMega328P {
    pub fn timer_cs(&self, index: usize) -> u8 {
        self.timers[index].cs(&self.cpu)
    }

    pub fn timer0_cs(&self) -> u8 {
        self.timer_cs(TIMER0)
    }

    pub fn count_timer(&mut self, index: usize, reschedule: bool, external: bool) {
        let divider = self.timers[index].divider as u64;
        let last_cycle = self.timers[index].last_cycle;
        let cycles = self.cpu.cycles;
        let delta = cycles - last_cycle;
        if (divider != 0 && delta >= divider) || external {
            let counter_delta = if external { 1 } else { delta / divider };
            self.timers[index].last_cycle += counter_delta * divider;
            let val = self.timers[index].tcnt as u64;
            // timer mode, assume is normal
            let TOP = self.timers[index].top() as u64;
            let new_val = (val + counter_delta) % (TOP + 1);
            let overflow = val + counter_delta > TOP;
            // A CPU write overrides all counter clear or count operations
            if true {
                // if !tcntUpdated
                self.timers[index].tcnt = new_val as u16;
                // if !phase pwm
            }

            // Output compare A: did the counter step over OCRA within
            // (val, val + counter_delta], wrapping at TOP?
            let ocra = self.timers[index].ocra as u64;
            if counter_delta > 0 && ocra <= TOP {
                let matched = if counter_delta > TOP {
                    true // wrapped all the way around, so every value was hit
                } else if overflow {
                    ocra > val || ocra <= new_val
                } else {
                    ocra > val && ocra <= new_val
                };
                if matched {
                    let ocfa = self.timers[index].ocfa;
                    self.cpu.set_interrupt_flag(ocfa);
                }
            }

            // OCRUpdateMode.Bottom only occurs in Phase Correct modes, handled by phasePwmCount().
            // Thus we only handle TOVUpdateMode.Top or TOVUpdateMode.Max here.
            if overflow && TOP == self.timers[index].max as u64 {
                let ovf = self.timers[index].ovf;
                self.cpu.set_interrupt_flag(ovf);
            }
        }
        if self.timers[index].tcnt_updated {
            self.timers[index].tcnt = self.timers[index].tcnt_next;
            self.timers[index].tcnt_updated = false;
            // TODO: OCR updates
        }
        if self.timers[index].update_divider {
            let cs = self.timer_cs(index);
            let timer01_dividers: [u64; 8] = [0, 1, 8, 64, 256, 1024, 0, 0];
            let new_divider = timer01_dividers[cs as usize];

            self.timers[index].last_cycle = ternary!(new_divider, self.cpu.cycles, 0);
            self.timers[index].update_divider = false;
            self.timers[index].divider = new_divider as u16;
            if new_divider != 0 {
                let cycles = self.timers[index].last_cycle + new_divider - self.cpu.cycles;
                self.cpu.add_clock_event(
                    count_event(index),
                    cycles,
                    AVRClockEventType::Count(index),
                );
            }
            return;
        }
        if reschedule && divider != 0 {
            let cycles = self.timers[index].last_cycle + divider - self.cpu.cycles;
            self.cpu
                .add_clock_event(count_event(index), cycles, AVRClockEventType::Count(index));
        }
    }
}

pub const TIMER_0_CONFIG: AVRTimerConfig = AVRTimerConfig {
    bits: 8,

    ovf_interrupt: 0x20,   // TIMER0_OVF, vector 16
    compa_interrupt: 0x1c, // TIMER0_COMPA, vector 14

    TIFR: 0x35,
    TCNT: 0x46,
    OCRA: 0x47,
    TCCRA: 0x44,
    TCCRB: 0x45,
    TIMSK: 0x6e,

    TOV: 1 << 0,
    OCFA: 1 << 1,

    TOIE: 1 << 0,
    OCIEA: 1 << 1,
};

pub const TIMER_1_CONFIG: AVRTimerConfig = AVRTimerConfig {
    bits: 16,

    ovf_interrupt: 0x1a,   // TIMER1_OVF, vector 13
    compa_interrupt: 0x16, // TIMER1_COMPA, vector 11

    TIFR: 0x36,
    TCNT: 0x84, // TCNT1L, TCNT1H at 0x85
    OCRA: 0x88, // OCR1AL, OCR1AH at 0x89
    TCCRA: 0x80,
    TCCRB: 0x81,
    TIMSK: 0x6f,

    TOV: 1 << 0,
    OCFA: 1 << 1,

    TOIE: 1 << 0,
    OCIEA: 1 << 1,
};

#[cfg(test)]
mod timer_tests {
    use crate::{
        atmega328p::{ATMega328P, DEFAULT_FREQ},
        peripheral::timer::{CS00, CS01, CS10, TIMER_0_CONFIG, TIMER_1_CONFIG, TIMER1},
    };

    #[test]
    fn timer_inc_when_tick_with_prescaler_1() {
        // Arrange
        let mut atmega = ATMega328P::new("", DEFAULT_FREQ);

        // Act
        atmega.write_data(TIMER_0_CONFIG.TCCRB as u16, CS00); // set prescaler to 1
        atmega.cpu.cycles = 1;
        atmega.tick(None); // first tick updates divider
        atmega.cpu.cycles = 1 + 1; // emulate cycles increment by instruction
        atmega.tick(None); // increment count

        // Assert
        let count = atmega.read_data(TIMER_0_CONFIG.TCNT as u16);
        assert_eq!(count, 1);
    }

    #[test]
    fn timer_inc_every_64_ticks() {
        // Arrange
        let mut atmega = ATMega328P::new("", DEFAULT_FREQ);

        // Act
        atmega.write_data(TIMER_0_CONFIG.TCCRB as u16, CS01 | CS00); // set prescaler to 64
        atmega.cpu.cycles = 1;
        atmega.tick(None); // first tick updates divider
        atmega.cpu.cycles = 1 + 64; // emulate cycles increment by instruction
        atmega.tick(None); // increment count

        // Assert
        let count = atmega.read_data(TIMER_0_CONFIG.TCNT as u16);
        assert_eq!(count, 1);
    }

    #[test]
    fn timer_no_inc_if_prescaler_0() {
        // Arrange
        let mut atmega = ATMega328P::new("", DEFAULT_FREQ);

        // Act
        atmega.write_data(TIMER_0_CONFIG.TCCRB as u16, 0); // set prescaler to 64
        atmega.cpu.cycles = 1;
        atmega.tick(None); // first tick updates divider
        atmega.cpu.cycles = 1_000; // set to a high cycles count
        atmega.tick(None);

        // Assert
        let count = atmega.read_data(TIMER_0_CONFIG.TCNT as u16);
        assert_eq!(count, 0);
    }

    #[test]
    #[allow(non_snake_case)]
    fn set_TOV_if_overflow() {
        // Arrange
        let mut atmega = ATMega328P::new("", DEFAULT_FREQ);
        let top = 0xff;

        // Act & Assert
        atmega.write_data(TIMER_0_CONFIG.TCNT as u16, top);
        atmega.write_data(TIMER_0_CONFIG.TCCRB as u16, CS00); // Set prescaler to 1
        atmega.cpu.cycles = 1;
        atmega.tick(None);
        // count value set, and overflow flag not yet
        let count = atmega.read_data(TIMER_0_CONFIG.TCNT as u16);
        assert_eq!(count, top);
        assert_eq!(
            atmega.cpu.data[TIMER_0_CONFIG.TIFR as usize] & TIMER_0_CONFIG.TOV,
            0
        );

        atmega.cpu.cycles += 1;
        atmega.tick(None);
        // count wraps, and overflow flag set
        let count = atmega.read_data(TIMER_0_CONFIG.TCNT as u16);
        assert_eq!(count, 0);
        assert_eq!(
            atmega.cpu.data[TIMER_0_CONFIG.TIFR as usize] & TIMER_0_CONFIG.TOV,
            TIMER_0_CONFIG.TOV
        );
    }

    #[test]
    #[allow(non_snake_case)]
    fn set_TOV_even_if_skip_top() {
        // Arrange
        let mut atmega = ATMega328P::new("", DEFAULT_FREQ);
        let near_top = 0xfe;

        // Act & Assert
        atmega.write_data(TIMER_0_CONFIG.TCNT as u16, near_top);
        atmega.write_data(TIMER_0_CONFIG.TCCRB as u16, CS00); // Set prescaler to 1
        atmega.cpu.cycles = 1;
        atmega.tick(None);
        // count value set, and overflow flag not yet
        let count = atmega.read_data(TIMER_0_CONFIG.TCNT as u16);
        assert_eq!(count, near_top);
        assert_eq!(
            atmega.cpu.data[TIMER_0_CONFIG.TIFR as usize] & TIMER_0_CONFIG.TOV,
            0
        );

        atmega.cpu.cycles += 4;
        atmega.tick(None);
        // count wraps, and overflow flag set
        let count = atmega.read_data(TIMER_0_CONFIG.TCNT as u16);
        assert_eq!(count, 2);
        assert_eq!(
            atmega.cpu.data[TIMER_0_CONFIG.TIFR as usize] & TIMER_0_CONFIG.TOV,
            TIMER_0_CONFIG.TOV
        );
    }

    #[test]
    fn overflow_interrupt() {
        // Arrange
        let mut atmega = ATMega328P::new("", DEFAULT_FREQ);
        let top = 0xff;

        // Act
        atmega.write_data(TIMER_0_CONFIG.TCNT as u16, top);
        atmega.write_data(TIMER_0_CONFIG.TCCRB as u16, CS00);
        atmega.cpu.cycles = 1;
        atmega.tick(None);
        atmega.write_data(TIMER_0_CONFIG.TIMSK as u16, TIMER_0_CONFIG.TOIE); // enable overflow interrupt
        atmega.cpu.set_sreg(1 << 7); // enable global interrupt
        atmega.cpu.cycles = 2;
        atmega.tick(None);

        // Assert
        let count = atmega.read_data(TIMER_0_CONFIG.TCNT as u16);
        assert_eq!(count, 2); // 0xff + 1 + 2, where 2 is the 2 cycles for the interrupt
        assert_eq!(
            atmega.cpu.data[TIMER_0_CONFIG.TIFR as usize] & TIMER_0_CONFIG.TOV,
            0
        ); // overflow flag cleared
        assert_eq!(atmega.cpu.pc, TIMER_0_CONFIG.ovf_interrupt as u32); // overflow interrupt handler address
        assert_eq!(atmega.cpu.cycles, 4);
    }

    #[test]
    fn no_overflow_interrupt_if_global_disabled() {
        // Arrange
        let mut atmega = ATMega328P::new("", DEFAULT_FREQ);
        let top = 0xff;

        // Act
        atmega.write_data(TIMER_0_CONFIG.TCNT as u16, top);
        atmega.write_data(TIMER_0_CONFIG.TCCRB as u16, CS00);
        atmega.cpu.cycles = 1;
        atmega.tick(None);
        atmega.write_data(TIMER_0_CONFIG.TIMSK as u16, TIMER_0_CONFIG.TOIE); // enable overflow interrupt
        atmega.cpu.set_sreg(0); // disable global interrupt
        atmega.cpu.cycles = 2;
        atmega.tick(None);

        // Assert
        let count = atmega.read_data(TIMER_0_CONFIG.TCNT as u16);
        assert_eq!(count, 0); // 0xff + 1
        assert_eq!(
            atmega.cpu.data[TIMER_0_CONFIG.TIFR as usize] & TIMER_0_CONFIG.TOV,
            TIMER_0_CONFIG.TOV
        ); // overflow flag set
        assert_eq!(atmega.cpu.pc, 0); // unchanged
        assert_eq!(atmega.cpu.cycles, 2); // unchanged
    }

    #[test]
    #[allow(non_snake_case)]
    fn no_overflow_interrupt_if_TOIE_clear() {
        // Arrange
        let mut atmega = ATMega328P::new("", DEFAULT_FREQ);
        let top = 0xff;

        // Act
        atmega.write_data(TIMER_0_CONFIG.TCNT as u16, top);
        atmega.write_data(TIMER_0_CONFIG.TCCRB as u16, CS00);
        atmega.cpu.cycles = 1;
        atmega.tick(None);
        atmega.write_data(TIMER_0_CONFIG.TIMSK as u16, 0); // enable overflow interrupt
        atmega.cpu.set_sreg(1 << 7); // enable global interrupt
        atmega.cpu.cycles = 2;
        atmega.tick(None);

        // Assert
        let count = atmega.read_data(TIMER_0_CONFIG.TCNT as u16);
        assert_eq!(count, 0); // 0xff + 1
        assert_eq!(
            atmega.cpu.data[TIMER_0_CONFIG.TIFR as usize] & TIMER_0_CONFIG.TOV,
            TIMER_0_CONFIG.TOV
        ); // overflow flag set
        assert_eq!(atmega.cpu.pc, 0); // unchanged
        assert_eq!(atmega.cpu.cycles, 2); // unchanged
    }

    /// 16-bit registers are accessed through the timer's temporary register:
    /// the high byte is written first & buffered, and read back after the low byte.
    #[test]
    #[allow(non_snake_case)]
    fn timer1_TCNT_16_bit_access() {
        // Arrange
        let mut atmega = ATMega328P::new("", DEFAULT_FREQ);

        // Act
        atmega.write_data((TIMER_1_CONFIG.TCNT + 1) as u16, 0x12); // TCNT1H
        atmega.write_data(TIMER_1_CONFIG.TCNT as u16, 0x34); // TCNT1L commits the write

        // Assert
        let low = atmega.read_data(TIMER_1_CONFIG.TCNT as u16);
        let high = atmega.read_data((TIMER_1_CONFIG.TCNT + 1) as u16);
        assert_eq!(atmega.timers[TIMER1].tcnt, 0x1234);
        assert_eq!(low, 0x34);
        assert_eq!(high, 0x12);
    }

    #[test]
    #[allow(non_snake_case)]
    fn timer1_OCRA_16_bit_access() {
        // Arrange
        let mut atmega = ATMega328P::new("", DEFAULT_FREQ);

        // Act
        atmega.write_data((TIMER_1_CONFIG.OCRA + 1) as u16, 0x9c); // OCR1AH
        atmega.write_data(TIMER_1_CONFIG.OCRA as u16, 0x40); // OCR1AL commits the write

        // Assert
        assert_eq!(atmega.timers[TIMER1].ocra, 0x9c40); // 20 ms at 0.5 us/tick
        assert_eq!(atmega.read_data(TIMER_1_CONFIG.OCRA as u16), 0x40);
        assert_eq!(atmega.read_data((TIMER_1_CONFIG.OCRA + 1) as u16), 0x9c);
    }

    /// The counter is 16-bit wide, so it must not wrap at 0xff
    #[test]
    fn timer1_counts_past_8_bits() {
        // Arrange
        let mut atmega = ATMega328P::new("", DEFAULT_FREQ);

        // Act
        atmega.write_data(TIMER_1_CONFIG.TCCRB as u16, CS10); // set prescaler to 1
        atmega.cpu.cycles = 1;
        atmega.tick(None); // first tick updates divider
        atmega.cpu.cycles = 1 + 0x1234;
        atmega.tick(None);

        // Assert
        assert_eq!(atmega.timers[TIMER1].tcnt, 0x1234);
        assert_eq!(
            atmega.cpu.data[TIMER_1_CONFIG.TIFR as usize] & TIMER_1_CONFIG.TOV,
            0
        ); // no overflow yet
    }

    #[test]
    #[allow(non_snake_case)]
    fn timer1_set_OCFA_on_compare_match() {
        // Arrange
        let mut atmega = ATMega328P::new("", DEFAULT_FREQ);

        // Act
        atmega.write_data((TIMER_1_CONFIG.OCRA + 1) as u16, 0x01);
        atmega.write_data(TIMER_1_CONFIG.OCRA as u16, 0x00); // OCR1A = 0x100
        atmega.write_data(TIMER_1_CONFIG.TCCRB as u16, CS10); // set prescaler to 1
        atmega.cpu.cycles = 1;
        atmega.tick(None); // first tick updates divider

        // one count short of the compare value
        atmega.cpu.cycles = 1 + 0xff;
        atmega.tick(None);
        assert_eq!(
            atmega.cpu.data[TIMER_1_CONFIG.TIFR as usize] & TIMER_1_CONFIG.OCFA,
            0
        );

        atmega.cpu.cycles = 1 + 0x100;
        atmega.tick(None);

        // Assert
        assert_eq!(atmega.timers[TIMER1].tcnt, 0x100);
        assert_eq!(
            atmega.cpu.data[TIMER_1_CONFIG.TIFR as usize] & TIMER_1_CONFIG.OCFA,
            TIMER_1_CONFIG.OCFA
        );
        assert_eq!(atmega.cpu.pc, 0); // OCIE1A not enabled, so no interrupt
    }

    /// The compare match must be caught even when the counter steps over OCR1A,
    /// i.e. several counts are collapsed into a single count() call.
    #[test]
    #[allow(non_snake_case)]
    fn timer1_set_OCFA_even_if_skip_compare_value() {
        // Arrange
        let mut atmega = ATMega328P::new("", DEFAULT_FREQ);

        // Act
        atmega.write_data((TIMER_1_CONFIG.OCRA + 1) as u16, 0x01);
        atmega.write_data(TIMER_1_CONFIG.OCRA as u16, 0x00); // OCR1A = 0x100
        atmega.write_data(TIMER_1_CONFIG.TCCRB as u16, CS10); // set prescaler to 1
        atmega.cpu.cycles = 1;
        atmega.tick(None); // first tick updates divider
        atmega.cpu.cycles = 1 + 0x1000; // jump way past the compare value
        atmega.tick(None);

        // Assert
        assert_eq!(atmega.timers[TIMER1].tcnt, 0x1000);
        assert_eq!(
            atmega.cpu.data[TIMER_1_CONFIG.TIFR as usize] & TIMER_1_CONFIG.OCFA,
            TIMER_1_CONFIG.OCFA
        );
    }

    #[test]
    fn timer1_compare_match_interrupt() {
        // Arrange
        let mut atmega = ATMega328P::new("", DEFAULT_FREQ);

        // Act
        atmega.write_data((TIMER_1_CONFIG.OCRA + 1) as u16, 0x00);
        atmega.write_data(TIMER_1_CONFIG.OCRA as u16, 0x03); // OCR1A = 3
        atmega.write_data(TIMER_1_CONFIG.TCCRB as u16, CS10); // set prescaler to 1
        atmega.cpu.cycles = 1;
        atmega.tick(None); // first tick updates divider
        atmega.write_data(TIMER_1_CONFIG.TIMSK as u16, TIMER_1_CONFIG.OCIEA); // enable compare match interrupt
        atmega.cpu.set_sreg(1 << 7); // enable global interrupt
        atmega.cpu.cycles = 1 + 3;
        atmega.tick(None);

        // Assert
        assert_eq!(atmega.cpu.pc, TIMER_1_CONFIG.compa_interrupt as u32); // TIMER1_COMPA handler
        assert_eq!(
            atmega.cpu.data[TIMER_1_CONFIG.TIFR as usize] & TIMER_1_CONFIG.OCFA,
            0
        ); // flag cleared on interrupt entry
        assert_eq!(atmega.cpu.cycles, 1 + 3 + 2); // 2 cycles to enter the interrupt
    }

    #[test]
    fn timer1_no_compare_match_interrupt_if_disabled() {
        // Arrange
        let mut atmega = ATMega328P::new("", DEFAULT_FREQ);

        // Act
        atmega.write_data((TIMER_1_CONFIG.OCRA + 1) as u16, 0x00);
        atmega.write_data(TIMER_1_CONFIG.OCRA as u16, 0x03); // OCR1A = 3
        atmega.write_data(TIMER_1_CONFIG.TCCRB as u16, CS10); // set prescaler to 1
        atmega.cpu.cycles = 1;
        atmega.tick(None);
        atmega.write_data(TIMER_1_CONFIG.TIMSK as u16, 0); // compare match interrupt disabled
        atmega.cpu.set_sreg(1 << 7); // enable global interrupt
        atmega.cpu.cycles = 1 + 3;
        atmega.tick(None);

        // Assert
        assert_eq!(atmega.cpu.pc, 0); // unchanged
        assert_eq!(
            atmega.cpu.data[TIMER_1_CONFIG.TIFR as usize] & TIMER_1_CONFIG.OCFA,
            TIMER_1_CONFIG.OCFA
        ); // flag set, but no interrupt
    }

    /// Writing a one to a TIFR flag bit clears it, e.g. `TIFR1 |= _BV(OCF1A)`
    #[test]
    #[allow(non_snake_case)]
    fn timer1_write_TIFR_clears_flag() {
        // Arrange
        let mut atmega = ATMega328P::new("", DEFAULT_FREQ);
        atmega.write_data((TIMER_1_CONFIG.OCRA + 1) as u16, 0x00);
        atmega.write_data(TIMER_1_CONFIG.OCRA as u16, 0x03);
        atmega.write_data(TIMER_1_CONFIG.TCCRB as u16, CS10);
        atmega.cpu.cycles = 1;
        atmega.tick(None);
        atmega.cpu.cycles = 1 + 3;
        atmega.tick(None);
        assert_eq!(
            atmega.cpu.data[TIMER_1_CONFIG.TIFR as usize] & TIMER_1_CONFIG.OCFA,
            TIMER_1_CONFIG.OCFA
        );

        // Act: sbi TIFR1, OCF1A
        atmega.write_data_with_mask(
            TIMER_1_CONFIG.TIFR as u16,
            TIMER_1_CONFIG.OCFA,
            TIMER_1_CONFIG.OCFA,
        );

        // Assert
        assert_eq!(
            atmega.cpu.data[TIMER_1_CONFIG.TIFR as usize] & TIMER_1_CONFIG.OCFA,
            0
        );
    }

    /// Reconfiguring one timer's prescaler must not drop the other timer's counting event
    #[test]
    fn timer0_keeps_counting_when_timer1_is_configured() {
        // Arrange
        let mut atmega = ATMega328P::new("", DEFAULT_FREQ);
        atmega.write_data(TIMER_0_CONFIG.TCCRB as u16, CS00); // timer0 prescaler 1
        atmega.cpu.cycles = 1;
        atmega.tick(None); // first tick updates divider

        // Act
        atmega.write_data(TIMER_1_CONFIG.TCCRB as u16, CS10); // timer1 prescaler 1
        atmega.cpu.cycles = 2;
        atmega.tick(None); // timer1 picks up its divider, starting from cycle 2
        atmega.cpu.cycles = 12;
        for _ in 0..3 {
            atmega.tick(None); // drain both timers' events
        }

        // Assert: both timers counted, each from the cycle its divider was set
        assert_eq!(atmega.read_data(TIMER_0_CONFIG.TCNT as u16), 11);
        assert_eq!(atmega.timers[TIMER1].tcnt, 10);
    }
}
