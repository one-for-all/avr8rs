use std::collections::HashMap;

use crate::{
    atmega328p::{ATMega328P, PeripheralMemoryWriteHook},
    ternary,
};

#[derive(Debug)]
pub enum PinState {
    Low,
    High,
    Input,
    InputPullUp,
}

#[allow(non_snake_case)]
pub struct AVRPortConfig {
    pub PIN: u8,  // Input register address
    pub DDR: u8,  // Direction register address
    pub PORT: u8, // Data register address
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
                let config = &atmega.ports[port_id].config;
                let port = config.PORT;
                let ddr = config.DDR;
                let pin = config.PIN;

                let port_value = atmega.cpu.data[port as usize];
                atmega.cpu.data[ddr as usize] = ddr_mask;

                let port = &mut atmega.ports[port_id];
                port.write_gpio(port_value, ddr_mask);
                let new_pin = port.update_pin_register(ddr_mask, port_value);
                atmega.cpu.data[pin as usize] = new_pin;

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
                let config = &atmega.ports[port_id].config;
                let port = config.PORT;
                let ddr = config.DDR;
                let pin = config.PIN;

                let ddr_mask = atmega.cpu.data[ddr as usize];
                atmega.cpu.data[port as usize] = port_value;

                let port = &mut atmega.ports[port_id];
                port.write_gpio(port_value, ddr_mask);
                let new_pin = port.update_pin_register(ddr_mask, port_value);
                atmega.cpu.data[pin as usize] = new_pin;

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
                let config = &atmega.ports[port_id].config;
                let port = config.PORT;
                let ddr = config.DDR;
                let pin = config.PIN;

                let ddr_mask = atmega.cpu.data[ddr as usize];
                let port_value = atmega.cpu.data[port as usize] ^ toggle_mask;
                atmega.cpu.data[port as usize] = port_value;

                let port = &mut atmega.ports[port_id];
                port.write_gpio(port_value, ddr_mask);
                let new_pin = port.update_pin_register(ddr_mask, port_value);
                atmega.cpu.data[pin as usize] = new_pin;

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
    pub fn update_pin_register(&mut self, ddr: u8, port: u8) -> u8 {
        // An open-collector output that is driving high isn't holding the line,
        // so it reads like an input pin.
        let driven = ddr & !(self.open_collector & self.last_value);
        let new_pin = (self.input_value(port) & !driven) | (self.last_value & driven);
        if self.last_pin != new_pin {
            for index in 0..8 {
                if (new_pin & (1 << index)) != (self.last_pin & (1 << index)) {
                    let _value = (new_pin & (1 << index)) != 0;
                    // TODO: implement interrupt and listener
                    // self.toggleInterrupt(index, value);
                    // self.externalClockListeners[index]?.(value);
                }
            }
            self.last_pin = new_pin;
        }
        new_pin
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
        self.update_pin_register(port_id);
    }

    /// Stop driving a pin from outside the chip.
    pub fn float_port_pin(&mut self, port: &str, pin: u8) {
        let port_id = Self::port_id(port);
        self.ports[port_id].float_pin(pin);
        self.update_pin_register(port_id);
    }

    /// The level the firmware reads back from a pin, i.e. what `digitalRead`
    /// returns for it.
    pub fn port_pin_read(&self, port: &str, pin: u8) -> bool {
        let config = &self.ports[Self::port_id(port)].config;
        self.cpu.data[config.PIN as usize] & (1 << pin) != 0
    }

    /// Refresh a port's PIN register from the pin levels and the current
    /// direction/pull-up configuration.
    fn update_pin_register(&mut self, port_id: usize) {
        let config = &self.ports[port_id].config;
        let pin_addr = config.PIN as usize;
        let ddr = self.cpu.data[config.DDR as usize];
        let port_value = self.cpu.data[config.PORT as usize];

        let new_pin = self.ports[port_id].update_pin_register(ddr, port_value);
        self.cpu.data[pin_addr] = new_pin;
    }
}

pub const PORTB_CONFIG: AVRPortConfig = AVRPortConfig {
    PIN: 0x23,
    DDR: 0x24,
    PORT: 0x25,
};

pub const PORTC_CONFIG: AVRPortConfig = AVRPortConfig {
    PIN: 0x26,
    DDR: 0x27,
    PORT: 0x28,
};

pub const PORTD_CONFIG: AVRPortConfig = AVRPortConfig {
    PIN: 0x29,
    DDR: 0x2a,
    PORT: 0x2b,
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
