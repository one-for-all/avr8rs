use std::collections::HashMap;

use crate::{
    atmega328p::{ATMega328P, PeripheralMemoryWriteHook},
    interrupt::AVRInterruptConfig,
    ternary,
};

// External interrupt registers, shared by INT0 and INT1
pub const EICRA: u8 = 0x69; // External Interrupt Control Register A (sense control)
pub const EIMSK: u8 = 0x3d; // External Interrupt Mask Register
pub const EIFR: u8 = 0x3c; // External Interrupt Flag Register

// Pin change interrupt registers
pub const PCICR: u8 = 0x68; // Pin Change Interrupt Control Register
pub const PCIFR: u8 = 0x3b; // Pin Change Interrupt Flag Register
pub const PCMSK0: u8 = 0x6b; // Pin Change Mask Register 0 (port B)
pub const PCMSK1: u8 = 0x6c; // Pin Change Mask Register 1 (port C)
pub const PCMSK2: u8 = 0x6d; // Pin Change Mask Register 2 (port D)

/// What an external interrupt triggers on, i.e. the pair of sense control bits
/// in EICRA. These are the values Arduino's `attachInterrupt` writes for its
/// `LOW`, `CHANGE`, `FALLING` and `RISING` modes.
pub const INTERRUPT_MODE_LOW_LEVEL: u8 = 0;
pub const INTERRUPT_MODE_CHANGE: u8 = 1;
pub const INTERRUPT_MODE_FALLING: u8 = 2;
pub const INTERRUPT_MODE_RISING: u8 = 3;

#[derive(Debug)]
pub enum PinState {
    Low,
    High,
    Input,
    InputPullUp,
}

/// An external interrupt (INT0/INT1): one pin the chip watches on its own,
/// triggering on the edge or level selected in EICRA.
#[derive(Clone, Copy)]
#[allow(non_snake_case)]
pub struct AVRExternalInterrupt {
    pub index: u8,      // bit of this interrupt in EIMSK and EIFR
    pub isc_offset: u8, // offset of its sense control bits in EICRA
    pub interrupt: u8,  // interrupt handler address
}

impl AVRExternalInterrupt {
    /// The trigger the firmware has selected for this interrupt.
    fn mode(&self, data: &Vec<u8>) -> u8 {
        (data[EICRA as usize] >> self.isc_offset) & 0x3
    }

    fn interrupt_config(&self, mode: u8) -> AVRInterruptConfig {
        AVRInterruptConfig {
            address: self.interrupt,
            enable_register: EIMSK as u16,
            enable_mask: 1 << self.index,
            flag_register: EIFR as u16,
            flag_mask: 1 << self.index,
            inverse_flag: false,
            // In the low-level mode the chip has no flag to raise: the
            // interrupt is pending for as long as the pin is held low.
            constant: mode == INTERRUPT_MODE_LOW_LEVEL,
        }
    }
}

/// The pin change interrupt covering a port: one handler for the whole port,
/// triggered by either edge on any of the pins enabled in its mask register.
#[derive(Clone, Copy)]
#[allow(non_snake_case)]
pub struct AVRPinChangeInterrupt {
    pub PCMSK: u8,     // mask register address, one bit per pin
    pub index: u8,     // bit of this port in PCICR and PCIFR
    pub interrupt: u8, // interrupt handler address
}

impl AVRPinChangeInterrupt {
    fn interrupt_config(&self) -> AVRInterruptConfig {
        AVRInterruptConfig {
            address: self.interrupt,
            enable_register: PCICR as u16,
            enable_mask: 1 << self.index,
            flag_register: PCIFR as u16,
            flag_mask: 1 << self.index,
            inverse_flag: false,
            constant: false,
        }
    }
}

#[allow(non_snake_case)]
pub struct AVRPortConfig {
    pub PIN: u8,  // Input register address
    pub DDR: u8,  // Direction register address
    pub PORT: u8, // Data register address

    /// The external interrupt watching each pin of the port, for the few pins
    /// that have one.
    pub external_interrupts: [Option<AVRExternalInterrupt>; 8],
    /// The pin change interrupt covering the port.
    pub pin_change: AVRPinChangeInterrupt,
}

pub struct AVRIOPort {
    pub config: AVRPortConfig,

    /// Level each pin is driven to from outside the chip. Only meaningful for
    /// the pins marked in `external_drive`.
    pin_value: u8,
    /// Pins that something outside the chip is holding at a level, as opposed
    /// to being left open.
    external_drive: u8,

    override_mask: u8,
    override_value: u8,
    pub last_value: u8,
    last_ddr: u8,
    last_pin: u8,
    pub open_collector: u8,
}

impl AVRIOPort {
    pub fn new(config: AVRPortConfig) -> Self {
        AVRIOPort {
            config,
            pin_value: 0,
            external_drive: 0,
            override_mask: 0xff,
            override_value: 0,
            last_value: 0,
            last_ddr: 0,
            last_pin: 0,
            open_collector: 0,
        }
    }

    pub fn add_ddr_handler(
        &self,
        write_hooks: &mut HashMap<u16, PeripheralMemoryWriteHook>,
        port_id: usize,
    ) {
        write_hooks.insert(
            self.config.DDR as u16,
            Box::new(move |atmega, ddr_mask, _, _, _| {
                let ddr = atmega.ports[port_id].config.DDR;
                atmega.cpu.data[ddr as usize] = ddr_mask;
                atmega.update_port(port_id);
                true
            }),
        );
    }

    pub fn add_port_handler(
        &self,
        write_hooks: &mut HashMap<u16, PeripheralMemoryWriteHook>,
        port_id: usize,
    ) {
        write_hooks.insert(
            self.config.PORT as u16,
            Box::new(move |atmega, port_value, _, _, _| {
                let port = atmega.ports[port_id].config.PORT;
                atmega.cpu.data[port as usize] = port_value;
                atmega.update_port(port_id);
                true
            }),
        );
    }

    /// Writing a one to a bit of the PIN register toggles the corresponding bit
    /// of PORT, whatever the pin's direction is (see section 14.2.2 of the
    /// ATmega328P datasheet). Without this hook a write would instead land in
    /// the PIN register and clobber the input levels held there.
    pub fn add_pin_handler(
        &self,
        write_hooks: &mut HashMap<u16, PeripheralMemoryWriteHook>,
        port_id: usize,
    ) {
        write_hooks.insert(
            self.config.PIN as u16,
            Box::new(move |atmega, toggle_mask, _, _, _| {
                let port = atmega.ports[port_id].config.PORT;
                atmega.cpu.data[port as usize] ^= toggle_mask;
                atmega.update_port(port_id);
                true
            }),
        );
    }

    /// Drive `pin` from outside the chip, the way a device wired to it would.
    ///
    /// The firmware sees the level through the PIN register, which is what
    /// `digitalRead` reads, as long as the pin is configured as an input.
    pub fn set_pin(&mut self, pin: u8, value: bool) {
        let bit_mask: u8 = 1 << pin;
        self.external_drive |= bit_mask;
        self.pin_value = ternary!(
            value as u8,
            self.pin_value | bit_mask,
            self.pin_value & !bit_mask
        );
    }

    /// Release `pin`, leaving it open: it then reads high if its internal
    /// pull-up is enabled, and low otherwise (a floating input is modelled as
    /// reading low rather than as picking up noise).
    pub fn float_pin(&mut self, pin: u8) {
        let bit_mask: u8 = 1 << pin;
        self.external_drive &= !bit_mask;
        self.pin_value &= !bit_mask;
    }

    /// Level presented to each input pin: externally driven pins take the level
    /// driven onto them, and the rest follow their internal pull-up.
    fn input_value(&self, port: u8) -> u8 {
        (self.pin_value & self.external_drive) | (port & !self.external_drive)
    }

    /// Recompute the PIN register: pins the chip drives read back the value it
    /// drives, and the rest read whatever the outside world puts on them.
    ///
    /// Returns the new register value along with the pins that changed, which
    /// are the edges the interrupts watch for.
    pub fn update_pin_register(&mut self, ddr: u8, port: u8) -> (u8, u8) {
        // An open-collector output that is driving high isn't holding the line,
        // so it reads like an input pin.
        let driven = ddr & !(self.open_collector & self.last_value);
        let new_pin = (self.input_value(port) & !driven) | (self.last_value & driven);
        let changed = new_pin ^ self.last_pin;
        self.last_pin = new_pin;
        // TODO: implement external clock listeners
        (new_pin, changed)
    }

    pub fn write_gpio(&mut self, value: u8, ddr: u8) {
        let new_value =
            (((value & self.override_mask) | self.override_value) & ddr) | (value & !ddr);
        let prev_value = self.last_value;
        if new_value != prev_value || ddr != self.last_ddr {
            self.last_value = new_value;
            self.last_ddr = ddr;

            // TODO: implement GPIO listeners
            // for (const listener of this.listeners) {
            //   listener(newValue, prev_value);
            // }
        }
    }

    /// Get the state of a given GPIO pin
    ///
    /// @param index Pin index to return from 0 to 7
    /// @returns PinState.Low or PinState.High if the pin is set to output, PinState.Input if the pin is set
    /// to input, and PinState.InputPullUp if the pin is set to input and the internal pull-up resistor has
    /// been enabled.
    pub fn pin_state(&self, pin: u8, data: &Vec<u8>) -> PinState {
        let ddr = data[self.config.DDR as usize];
        let port = data[self.config.PORT as usize];
        let bit_mask: u8 = 1 << pin;
        let open_state = ternary!(port & bit_mask, PinState::InputPullUp, PinState::Input);
        if ddr & bit_mask != 0 {
            let high_value = ternary!(self.open_collector & bit_mask, open_state, PinState::High);
            ternary!(self.last_value & bit_mask, high_value, PinState::Low)
        } else {
            open_state
        }
    }
}

impl ATMega328P {
    pub fn port_id(port: &str) -> usize {
        match port {
            "B" => 0,
            "C" => 1,
            "D" => 2,
            _ => panic!("unknown port: {}", port),
        }
    }

    pub fn port_pin_state(&self, port: &str, pin: u8) -> PinState {
        self.ports[Self::port_id(port)].pin_state(pin, &self.cpu.data)
    }

    /// Drive a pin from outside the chip, so that the firmware's `digitalRead`
    /// of that pin returns `value` while it is configured as an input.
    pub fn set_port_pin(&mut self, port: &str, pin: u8, value: bool) {
        let port_id = Self::port_id(port);
        self.ports[port_id].set_pin(pin, value);
        self.update_port(port_id);
    }

    /// Stop driving a pin from outside the chip.
    pub fn float_port_pin(&mut self, port: &str, pin: u8) {
        let port_id = Self::port_id(port);
        self.ports[port_id].float_pin(pin);
        self.update_port(port_id);
    }

    /// The level the firmware reads back from a pin, i.e. what `digitalRead`
    /// returns for it.
    pub fn port_pin_read(&self, port: &str, pin: u8) -> bool {
        let config = &self.ports[Self::port_id(port)].config;
        self.cpu.data[config.PIN as usize] & (1 << pin) != 0
    }

    /// Settle a port after anything that can move its pins: refresh what the
    /// chip drives and the PIN register the firmware reads, then hand every pin
    /// that changed to the interrupts watching it.
    fn update_port(&mut self, port_id: usize) {
        let config = &self.ports[port_id].config;
        let pin_addr = config.PIN as usize;
        let ddr = self.cpu.data[config.DDR as usize];
        let port_value = self.cpu.data[config.PORT as usize];

        let port = &mut self.ports[port_id];
        port.write_gpio(port_value, ddr);
        let (new_pin, changed) = port.update_pin_register(ddr, port_value);
        self.cpu.data[pin_addr] = new_pin;

        for pin in 0..8 {
            let bit_mask: u8 = 1 << pin;
            if changed & bit_mask != 0 {
                self.toggle_interrupt(port_id, pin, new_pin & bit_mask != 0);
            }
        }
    }

    /// Raise whatever interrupts an edge on a pin has armed: the external
    /// interrupt watching that one pin, and the pin change interrupt covering
    /// the port.
    ///
    /// Flags go up whether or not the interrupt is enabled, as they do on the
    /// chip, and `set_interrupt_flag` only queues the handler for the ones that
    /// are.
    fn toggle_interrupt(&mut self, port_id: usize, pin: u8, rising: bool) {
        if let Some(external) = self.ports[port_id].config.external_interrupts[pin as usize] {
            let mode = external.mode(&self.cpu.data);
            let interrupt = external.interrupt_config(mode);
            let triggered = match mode {
                INTERRUPT_MODE_LOW_LEVEL => !rising,
                INTERRUPT_MODE_CHANGE => true,
                INTERRUPT_MODE_FALLING => !rising,
                _ => rising,
            };
            if triggered {
                self.cpu.set_interrupt_flag(interrupt);
            } else if mode == INTERRUPT_MODE_LOW_LEVEL {
                // The pin went back up, so a low-level interrupt that is
                // pending on it no longer has anything to fire on.
                self.cpu.clear_interrupt(&interrupt, false);
            }
        }

        let pin_change = self.ports[port_id].config.pin_change;
        if self.cpu.data[pin_change.PCMSK as usize] & (1 << pin) != 0 {
            self.cpu.set_interrupt_flag(pin_change.interrupt_config());
        }
    }

    /// Re-check the low-level external interrupts against the pins as they are
    /// now, and queue or drop them accordingly.
    ///
    /// A level, unlike an edge, is not an event: enabling an interrupt on a pin
    /// that is already low, or switching it to the low-level mode while it is,
    /// has to fire it there and then.
    fn update_external_interrupts(&mut self) {
        let eimsk = self.cpu.data[EIMSK as usize];
        for port_id in 0..self.ports.len() {
            for pin in 0..8 {
                let Some(external) = self.ports[port_id].config.external_interrupts[pin] else {
                    continue;
                };
                let mode = external.mode(&self.cpu.data);
                let interrupt = external.interrupt_config(mode);

                if mode == INTERRUPT_MODE_LOW_LEVEL && eimsk & interrupt.enable_mask != 0 {
                    let pin_addr = self.ports[port_id].config.PIN as usize;
                    if self.cpu.data[pin_addr] & (1 << pin) == 0 {
                        self.cpu.set_interrupt_flag(interrupt);
                    } else {
                        self.cpu.clear_interrupt(&interrupt, false);
                    }
                } else {
                    // Edge-triggered: fire only if an edge was already flagged.
                    self.cpu.update_interrupt_enable(interrupt, eimsk);
                }
            }
        }
    }
}

/// Hooks for the registers that arm the pin interrupts. They cover every port
/// at once -- EICRA, EIMSK and EIFR are shared by INT0 and INT1, and PCICR and
/// PCIFR by the three pin change interrupts -- so they are registered once
/// rather than per port.
pub fn add_interrupt_hooks(write_hooks: &mut HashMap<u16, PeripheralMemoryWriteHook>) {
    // Sense control: which edge, or level, each external interrupt triggers on.
    write_hooks.insert(
        EICRA as u16,
        Box::new(move |atmega, value, _, _, _| {
            atmega.cpu.data[EICRA as usize] = value;
            atmega.update_external_interrupts();
            true
        }),
    );

    // `attachInterrupt` ends by setting the pin's bit here, and `detachInterrupt`
    // by clearing it.
    write_hooks.insert(
        EIMSK as u16,
        Box::new(move |atmega, value, _, _, _| {
            atmega.cpu.data[EIMSK as usize] = value;
            atmega.update_external_interrupts();
            true
        }),
    );

    write_hooks.insert(
        EIFR as u16,
        Box::new(move |atmega, value, _, _, mask| {
            // Writing a one to a flag bit clears it
            let value = value & mask;
            for port_id in 0..atmega.ports.len() {
                for pin in 0..8 {
                    let Some(external) = atmega.ports[port_id].config.external_interrupts[pin]
                    else {
                        continue;
                    };
                    let mode = external.mode(&atmega.cpu.data);
                    let interrupt = external.interrupt_config(mode);
                    atmega.cpu.clear_interrupt_by_flag(&interrupt, value);
                }
            }
            true
        }),
    );

    write_hooks.insert(
        PCICR as u16,
        Box::new(move |atmega, value, _, _, _| {
            atmega.cpu.data[PCICR as usize] = value;
            for port_id in 0..atmega.ports.len() {
                let interrupt = atmega.ports[port_id].config.pin_change.interrupt_config();
                atmega.cpu.update_interrupt_enable(interrupt, value);
            }
            true
        }),
    );

    write_hooks.insert(
        PCIFR as u16,
        Box::new(move |atmega, value, _, _, mask| {
            // Writing a one to a flag bit clears it
            let value = value & mask;
            for port_id in 0..atmega.ports.len() {
                let interrupt = atmega.ports[port_id].config.pin_change.interrupt_config();
                atmega.cpu.clear_interrupt_by_flag(&interrupt, value);
            }
            true
        }),
    );
}

/// INT0, on PD2 -- Arduino pin 2, `digitalPinToInterrupt(2)`
pub const INT0: AVRExternalInterrupt = AVRExternalInterrupt {
    index: 0,
    isc_offset: 0,
    interrupt: 0x02,
};

/// INT1, on PD3 -- Arduino pin 3, `digitalPinToInterrupt(3)`
pub const INT1: AVRExternalInterrupt = AVRExternalInterrupt {
    index: 1,
    isc_offset: 2,
    interrupt: 0x04,
};

pub const PORTB_CONFIG: AVRPortConfig = AVRPortConfig {
    PIN: 0x23,
    DDR: 0x24,
    PORT: 0x25,
    external_interrupts: [None; 8],
    pin_change: AVRPinChangeInterrupt {
        PCMSK: PCMSK0,
        index: 0,
        interrupt: 0x06,
    },
};

pub const PORTC_CONFIG: AVRPortConfig = AVRPortConfig {
    PIN: 0x26,
    DDR: 0x27,
    PORT: 0x28,
    external_interrupts: [None; 8],
    pin_change: AVRPinChangeInterrupt {
        PCMSK: PCMSK1,
        index: 1,
        interrupt: 0x08,
    },
};

pub const PORTD_CONFIG: AVRPortConfig = AVRPortConfig {
    PIN: 0x29,
    DDR: 0x2a,
    PORT: 0x2b,
    external_interrupts: [None, None, Some(INT0), Some(INT1), None, None, None, None],
    pin_change: AVRPinChangeInterrupt {
        PCMSK: PCMSK2,
        index: 2,
        interrupt: 0x0a,
    },
};

#[cfg(test)]
mod port_tests {
    use crate::{
        atmega328p::{ATMega328P, DEFAULT_FREQ},
        peripheral::port::{PORTB_CONFIG, PORTC_CONFIG, PORTD_CONFIG, PinState},
    };

    #[test]
    fn pin_default_input() {
        // Arrange
        let atmega = ATMega328P::new("", DEFAULT_FREQ);
        let pin = 4;

        // Act/Assert
        assert!(matches!(atmega.port_pin_state("B", pin), PinState::Input));
    }

    #[test]
    fn set_pin_high() {
        // Arrange
        let mut atmega = ATMega328P::new("", DEFAULT_FREQ);
        let pin = 3;

        // Act
        atmega.write_data(PORTB_CONFIG.DDR as u16, 1 << pin);
        atmega.write_data(PORTB_CONFIG.PORT as u16, 1 << pin);

        // Assert
        assert!(matches!(atmega.port_pin_state("B", pin), PinState::High));
    }

    #[test]
    fn set_pin_low() {
        // Arrange
        let mut atmega = ATMega328P::new("", DEFAULT_FREQ);
        let pin = 1;

        // Act
        atmega.write_data(PORTD_CONFIG.DDR as u16, 1 << pin);
        atmega.write_data(PORTD_CONFIG.PORT as u16, !(1 << pin));

        // Assert
        assert!(matches!(atmega.port_pin_state("D", pin), PinState::Low));
    }

    #[test]
    fn set_pin_pullup() {
        // Arrange
        let mut atmega = ATMega328P::new("", DEFAULT_FREQ);
        let pin = 2;

        // Act
        atmega.write_data(PORTC_CONFIG.PORT as u16, 1 << pin);

        // Assert
        assert!(matches!(
            atmega.port_pin_state("C", pin),
            PinState::InputPullUp
        ));
    }

    /// An input pin held high from the outside reads high
    #[test]
    fn read_driven_input() {
        // Arrange
        let mut atmega = ATMega328P::new("", DEFAULT_FREQ);
        let pin = 4;
        atmega.write_data(PORTD_CONFIG.DDR as u16, 0); // pinMode(pin, INPUT)

        // Act
        atmega.set_port_pin("D", pin, true);

        // Assert
        assert!(atmega.port_pin_read("D", pin));
        assert_eq!(atmega.read_data(PORTD_CONFIG.PIN as u16), 1 << pin);
    }

    /// An input pin pulled low from the outside reads low, pull-up or not
    #[test]
    fn read_driven_input_low() {
        // Arrange
        let mut atmega = ATMega328P::new("", DEFAULT_FREQ);
        let pin = 5;
        atmega.write_data(PORTB_CONFIG.DDR as u16, 0);
        atmega.write_data(PORTB_CONFIG.PORT as u16, 1 << pin); // pinMode(pin, INPUT_PULLUP)

        // Act
        atmega.set_port_pin("B", pin, false);

        // Assert
        assert!(!atmega.port_pin_read("B", pin));
    }

    /// A pin left open reads high once its pull-up is enabled, the way a button
    /// wired to ground reads when it is not pressed
    #[test]
    fn read_pullup_input() {
        // Arrange
        let mut atmega = ATMega328P::new("", DEFAULT_FREQ);
        let pin = 3;

        // Act
        atmega.write_data(PORTC_CONFIG.DDR as u16, 0);
        atmega.write_data(PORTC_CONFIG.PORT as u16, 1 << pin);

        // Assert
        assert!(atmega.port_pin_read("C", pin));
    }

    /// A pin left open with no pull-up reads low
    #[test]
    fn read_floating_input() {
        // Arrange
        let mut atmega = ATMega328P::new("", DEFAULT_FREQ);
        let pin = 3;

        // Act
        atmega.write_data(PORTC_CONFIG.DDR as u16, 0);

        // Assert
        assert!(!atmega.port_pin_read("C", pin));
    }

    /// Releasing a pin hands it back to its pull-up
    #[test]
    fn float_pin_releases_input() {
        // Arrange
        let mut atmega = ATMega328P::new("", DEFAULT_FREQ);
        let pin = 1;
        atmega.write_data(PORTD_CONFIG.DDR as u16, 0);
        atmega.write_data(PORTD_CONFIG.PORT as u16, 1 << pin);
        atmega.set_port_pin("D", pin, false);
        assert!(!atmega.port_pin_read("D", pin));

        // Act
        atmega.float_port_pin("D", pin);

        // Assert
        assert!(atmega.port_pin_read("D", pin));
    }

    /// A pin driven before it is configured still reads correctly afterwards
    #[test]
    fn drive_before_configuring_direction() {
        // Arrange
        let mut atmega = ATMega328P::new("", DEFAULT_FREQ);
        let pin = 6;

        // Act
        atmega.set_port_pin("D", pin, true);
        atmega.write_data(PORTD_CONFIG.DDR as u16, 0);

        // Assert
        assert!(atmega.port_pin_read("D", pin));
    }

    /// An output pin reads back what the chip drives, not what is on the pin
    #[test]
    fn output_pin_reads_back_its_own_value() {
        // Arrange
        let mut atmega = ATMega328P::new("", DEFAULT_FREQ);
        let pin = 2;
        atmega.write_data(PORTB_CONFIG.DDR as u16, 1 << pin);
        atmega.write_data(PORTB_CONFIG.PORT as u16, 1 << pin);

        // Act
        atmega.set_port_pin("B", pin, false);

        // Assert
        assert!(atmega.port_pin_read("B", pin));
    }

    /// Driving one pin leaves the other pins of the port alone
    #[test]
    fn drive_single_pin() {
        // Arrange
        let mut atmega = ATMega328P::new("", DEFAULT_FREQ);
        let pin = 7;
        atmega.write_data(PORTD_CONFIG.DDR as u16, 0);
        atmega.write_data(PORTD_CONFIG.PORT as u16, 0);

        // Act
        atmega.set_port_pin("D", pin, true);

        // Assert
        assert_eq!(atmega.read_data(PORTD_CONFIG.PIN as u16), 1 << pin);
    }

    /// Writing a one to a PIN bit toggles the PORT bit instead of overwriting
    /// the input levels
    #[test]
    fn write_pin_toggles_port() {
        // Arrange
        let mut atmega = ATMega328P::new("", DEFAULT_FREQ);
        let pin = 0;
        atmega.write_data(PORTB_CONFIG.DDR as u16, 1 << pin);
        atmega.set_port_pin("B", 1, true); // a second pin, left as an input

        // Act
        atmega.write_data(PORTB_CONFIG.PIN as u16, 1 << pin);

        // Assert
        assert_eq!(atmega.cpu.data[PORTB_CONFIG.PORT as usize], 1 << pin);
        assert!(matches!(atmega.port_pin_state("B", pin), PinState::High));
        assert!(atmega.port_pin_read("B", 1));
    }

    /// `digitalRead` of a constant pin compiles to an `IN` of the PIN register
    #[test]
    fn in_instruction_reads_driven_pin() {
        // Arrange
        let mut atmega = ATMega328P::new("", DEFAULT_FREQ);
        let pin = 4;
        atmega.cpu.prog_mem[0] = 0xb109; // IN r16, PIND
        atmega.write_data(PORTD_CONFIG.DDR as u16, 0);

        // Act
        atmega.set_port_pin("D", pin, true);
        atmega.step(None);

        // Assert
        assert_eq!(atmega.cpu.data[16], 1 << pin);
    }

    /// `digitalRead` in a condition compiles to a bit test on the PIN register
    #[test]
    fn sbic_skips_on_driven_pin() {
        // Arrange
        let mut atmega = ATMega328P::new("", DEFAULT_FREQ);
        let pin = 2;
        atmega.cpu.prog_mem[0] = 0x994a; // SBIC PIND, 2
        atmega.write_data(PORTD_CONFIG.DDR as u16, 0);
        atmega.set_port_pin("D", pin, true);

        // Act
        atmega.step(None); // pin is high, so the next instruction runs

        // Assert
        assert_eq!(atmega.cpu.pc, 1);

        // Act
        atmega.cpu.pc = 0;
        atmega.set_port_pin("D", pin, false);
        atmega.step(None); // pin is low, so the next instruction is skipped

        // Assert
        assert_eq!(atmega.cpu.pc, 2);
    }
}

#[cfg(test)]
mod port_interrupt_tests {
    use crate::{
        atmega328p::{ATMega328P, DEFAULT_FREQ},
        peripheral::port::{
            EICRA, EIFR, EIMSK, INT0, INT1, INTERRUPT_MODE_CHANGE, INTERRUPT_MODE_FALLING,
            INTERRUPT_MODE_LOW_LEVEL, INTERRUPT_MODE_RISING, PCICR, PCIFR, PCMSK0, PCMSK2,
            PORTD_CONFIG,
        },
    };

    const INT0_PIN: u8 = 2; // Arduino pin 2
    const INT1_PIN: u8 = 3; // Arduino pin 3

    /// A board where the firmware has run `attachInterrupt` on INT0, i.e. has
    /// selected a trigger and unmasked the interrupt, with the pin an input and
    /// interrupts enabled globally.
    fn attached(mode: u8) -> ATMega328P {
        let mut atmega = ATMega328P::new("", DEFAULT_FREQ);
        atmega.write_data(PORTD_CONFIG.DDR as u16, 0);
        atmega.write_data(EICRA as u16, mode << INT0.isc_offset);
        atmega.write_data(EIMSK as u16, 1 << INT0.index);
        atmega.cpu.set_sreg(1 << 7);
        atmega
    }

    /// Let the chip take whatever interrupt is pending, and report where it
    /// jumped to.
    ///
    /// Taking an interrupt clears the global interrupt flag, so this puts it
    /// back first, as the `reti` at the end of a handler does.
    fn handled(atmega: &mut ATMega328P) -> u32 {
        atmega.cpu.set_sreg(atmega.cpu.sreg() | 1 << 7);
        atmega.cpu.pc = 0;
        atmega.tick(None);
        atmega.cpu.pc
    }

    /// `attachInterrupt(digitalPinToInterrupt(2), isr, RISING)`
    #[test]
    fn rising_edge() {
        // Arrange
        let mut atmega = attached(INTERRUPT_MODE_RISING);

        // Act
        atmega.set_port_pin("D", INT0_PIN, true);

        // Assert
        assert_eq!(handled(&mut atmega), INT0.interrupt as u32);
        assert_eq!(atmega.cpu.data[EIFR as usize], 0); // flag cleared by the handler
        assert_eq!(handled(&mut atmega), 0); // and it only fires once
    }

    /// A rising edge is not a falling one
    #[test]
    fn rising_edge_ignores_falling() {
        // Arrange
        let mut atmega = attached(INTERRUPT_MODE_RISING);
        atmega.set_port_pin("D", INT0_PIN, true);
        assert_eq!(handled(&mut atmega), INT0.interrupt as u32);

        // Act
        atmega.set_port_pin("D", INT0_PIN, false);

        // Assert
        assert_eq!(handled(&mut atmega), 0);
    }

    /// `attachInterrupt(..., FALLING)`, the usual mode for a button
    #[test]
    fn falling_edge() {
        // Arrange
        let mut atmega = attached(INTERRUPT_MODE_FALLING);
        atmega.set_port_pin("D", INT0_PIN, true);
        assert_eq!(handled(&mut atmega), 0);

        // Act
        atmega.set_port_pin("D", INT0_PIN, false);

        // Assert
        assert_eq!(handled(&mut atmega), INT0.interrupt as u32);
    }

    /// `attachInterrupt(..., CHANGE)` fires on both edges
    #[test]
    fn either_edge() {
        // Arrange
        let mut atmega = attached(INTERRUPT_MODE_CHANGE);

        // Act/Assert
        atmega.set_port_pin("D", INT0_PIN, true);
        assert_eq!(handled(&mut atmega), INT0.interrupt as u32);

        atmega.set_port_pin("D", INT0_PIN, false);
        assert_eq!(handled(&mut atmega), INT0.interrupt as u32);
    }

    /// `attachInterrupt(..., LOW)` keeps firing while the pin is held down, and
    /// stops as soon as it is let go
    #[test]
    fn low_level() {
        // Arrange
        let mut atmega = attached(INTERRUPT_MODE_LOW_LEVEL);
        atmega.write_data(PORTD_CONFIG.PORT as u16, 1 << INT0_PIN); // pull-up, so the pin starts high
        assert_eq!(handled(&mut atmega), 0);

        // Act
        atmega.set_port_pin("D", INT0_PIN, false);

        // Assert
        assert_eq!(handled(&mut atmega), INT0.interrupt as u32);
        assert_eq!(handled(&mut atmega), INT0.interrupt as u32); // still low, fires again
        assert_eq!(atmega.cpu.data[EIFR as usize], 0); // a level raises no flag

        // Act
        atmega.float_port_pin("D", INT0_PIN); // the pull-up takes it back up

        // Assert
        assert_eq!(handled(&mut atmega), 0);
    }

    /// Unmasking an interrupt on a pin that is already low fires it: a level is
    /// a state, not an edge that has to be waited for
    #[test]
    fn low_level_already_low_when_attached() {
        // Arrange
        let mut atmega = ATMega328P::new("", DEFAULT_FREQ);
        atmega.cpu.set_sreg(1 << 7);
        atmega.write_data(PORTD_CONFIG.DDR as u16, 0);
        atmega.set_port_pin("D", INT0_PIN, false);

        // Act
        atmega.write_data(EICRA as u16, INTERRUPT_MODE_LOW_LEVEL << INT0.isc_offset);
        atmega.write_data(EIMSK as u16, 1 << INT0.index);

        // Assert
        assert_eq!(handled(&mut atmega), INT0.interrupt as u32);
    }

    /// A masked interrupt still latches its flag, and firing it is what
    /// unmasking it does
    #[test]
    fn masked_interrupt_latches_flag() {
        // Arrange
        let mut atmega = ATMega328P::new("", DEFAULT_FREQ);
        atmega.cpu.set_sreg(1 << 7);
        atmega.write_data(PORTD_CONFIG.DDR as u16, 0);
        atmega.write_data(EICRA as u16, INTERRUPT_MODE_RISING << INT0.isc_offset);

        // Act
        atmega.set_port_pin("D", INT0_PIN, true);

        // Assert
        assert_eq!(atmega.cpu.data[EIFR as usize], 1 << INT0.index);
        assert_eq!(handled(&mut atmega), 0);

        // Act
        atmega.write_data(EIMSK as u16, 1 << INT0.index);

        // Assert
        assert_eq!(handled(&mut atmega), INT0.interrupt as u32);
    }

    /// Writing a one to a flag bit clears it, which is how the firmware drops a
    /// pending edge before unmasking the interrupt
    #[test]
    fn write_eifr_clears_flag() {
        // Arrange
        let mut atmega = ATMega328P::new("", DEFAULT_FREQ);
        atmega.cpu.set_sreg(1 << 7);
        atmega.write_data(EICRA as u16, INTERRUPT_MODE_RISING << INT0.isc_offset);
        atmega.set_port_pin("D", INT0_PIN, true);

        // Act
        atmega.write_data(EIFR as u16, 1 << INT0.index);
        atmega.write_data(EIMSK as u16, 1 << INT0.index);

        // Assert
        assert_eq!(atmega.cpu.data[EIFR as usize], 0);
        assert_eq!(handled(&mut atmega), 0);
    }

    /// `detachInterrupt` masks the interrupt again
    #[test]
    fn detached_interrupt_does_not_fire() {
        // Arrange
        let mut atmega = attached(INTERRUPT_MODE_CHANGE);

        // Act
        atmega.write_data(EIMSK as u16, 0);
        atmega.set_port_pin("D", INT0_PIN, true);

        // Assert
        assert_eq!(handled(&mut atmega), 0);
    }

    /// The two external interrupts watch their own pins and modes
    #[test]
    fn int1_is_independent() {
        // Arrange
        let mut atmega = attached(INTERRUPT_MODE_RISING);
        atmega.write_data(
            EICRA as u16,
            (INTERRUPT_MODE_RISING << INT0.isc_offset)
                | (INTERRUPT_MODE_FALLING << INT1.isc_offset),
        );
        atmega.write_data(EIMSK as u16, (1 << INT0.index) | (1 << INT1.index));
        atmega.set_port_pin("D", INT1_PIN, true);
        assert_eq!(handled(&mut atmega), 0); // INT1 is watching for a falling edge

        // Act
        atmega.set_port_pin("D", INT1_PIN, false);

        // Assert
        assert_eq!(handled(&mut atmega), INT1.interrupt as u32);
    }

    /// A pin change interrupt covers a whole port, and fires on either edge of
    /// any pin enabled in its mask
    #[test]
    fn pin_change() {
        // Arrange
        let mut atmega = ATMega328P::new("", DEFAULT_FREQ);
        let pin = 5;
        let pcint2 = PORTD_CONFIG.pin_change;
        atmega.cpu.set_sreg(1 << 7);
        atmega.write_data(PCMSK2 as u16, 1 << pin);
        atmega.write_data(PCICR as u16, 1 << pcint2.index);

        // Act/Assert
        atmega.set_port_pin("D", pin, true);
        assert_eq!(handled(&mut atmega), pcint2.interrupt as u32);

        atmega.set_port_pin("D", pin, false);
        assert_eq!(handled(&mut atmega), pcint2.interrupt as u32);
    }

    /// Pins left out of the mask are not watched
    #[test]
    fn pin_change_outside_mask() {
        // Arrange
        let mut atmega = ATMega328P::new("", DEFAULT_FREQ);
        let pcint2 = PORTD_CONFIG.pin_change;
        atmega.cpu.set_sreg(1 << 7);
        atmega.write_data(PCMSK2 as u16, 1 << 5);
        atmega.write_data(PCICR as u16, 1 << pcint2.index);

        // Act
        atmega.set_port_pin("D", 6, true);

        // Assert
        assert_eq!(handled(&mut atmega), 0);
        assert_eq!(atmega.cpu.data[PCIFR as usize], 0);
    }

    /// A masked-off port change latches its flag but does not fire
    #[test]
    fn pin_change_without_pcicr() {
        // Arrange
        let mut atmega = ATMega328P::new("", DEFAULT_FREQ);
        let pin = 1;
        let pcint0 = crate::peripheral::port::PORTB_CONFIG.pin_change;
        atmega.cpu.set_sreg(1 << 7);
        atmega.write_data(PCMSK0 as u16, 1 << pin);

        // Act
        atmega.set_port_pin("B", pin, true);

        // Assert
        assert_eq!(atmega.cpu.data[PCIFR as usize], 1 << pcint0.index);
        assert_eq!(handled(&mut atmega), 0);

        // Act
        atmega.write_data(PCICR as u16, 1 << pcint0.index);

        // Assert
        assert_eq!(handled(&mut atmega), pcint0.interrupt as u32);
    }

    /// A pin the firmware drives itself changes just the same, so it triggers
    /// the interrupts watching it
    #[test]
    fn output_pin_triggers_interrupt() {
        // Arrange
        let mut atmega = attached(INTERRUPT_MODE_RISING);
        atmega.write_data(PORTD_CONFIG.DDR as u16, 1 << INT0_PIN);

        // Act
        atmega.write_data(PORTD_CONFIG.PORT as u16, 1 << INT0_PIN);

        // Assert
        assert_eq!(handled(&mut atmega), INT0.interrupt as u32);
    }
}
