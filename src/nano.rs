use crate::{
    Float,
    atmega328p::{ATMega328P, DEFAULT_FREQ},
    peripheral::{i2c::bus::I2CBus, port::PinState},
};

/// The port and bit an Arduino pin number is wired to: 0-13 are the digital
/// pins, and 14-19 are A0-A5 used as digital pins.
pub fn pin_port(pin: u8) -> (&'static str, u8) {
    match pin {
        0..=7 => ("D", pin),
        8..=13 => ("B", pin - 8),
        14..=19 => ("C", pin - 14),
        _ => panic!("unknown Arduino pin: {}", pin),
    }
}

pub struct ArduinoNano {
    pub atmega328p: ATMega328P,

    /// The cycle count the board should have reached, kept in floating point so
    /// that the overshoot of an instruction that straddles the end of a step is
    /// paid back by the next step instead of accumulating into a time drift.
    target_cycles: Float,
}

impl ArduinoNano {
    pub fn new(hex: &str) -> Self {
        Self {
            atmega328p: ATMega328P::new(hex, DEFAULT_FREQ),
            target_cycles: 0.,
        }
    }

    pub fn step(&mut self, dt: Float, mut i2c_bus: Option<&mut I2CBus>) {
        self.target_cycles += dt * DEFAULT_FREQ as Float;
        while (self.atmega328p.cpu.cycles as Float) < self.target_cycles {
            self.atmega328p.step(i2c_bus.as_deref_mut());
        }
    }

    /// Hold an Arduino pin at `value` from the outside, as a device wired to it
    /// would: the sketch's `digitalRead(pin)` then returns `value`.
    pub fn set_pin(&mut self, pin: u8, value: bool) {
        let (port, bit) = pin_port(pin);
        self.atmega328p.set_port_pin(port, bit, value);
    }

    /// Disconnect whatever was driving an Arduino pin.
    pub fn float_pin(&mut self, pin: u8) {
        let (port, bit) = pin_port(pin);
        self.atmega328p.float_port_pin(port, bit);
    }

    /// What the sketch's `digitalRead(pin)` returns.
    pub fn digital_read(&self, pin: u8) -> bool {
        let (port, bit) = pin_port(pin);
        self.atmega328p.port_pin_read(port, bit)
    }

    /// Hold an analog pin (A0-A5, i.e. pin 14-19) at `volts`, as a sensor wired
    /// to it would: the sketch's `analogRead(pin)` then converts that voltage.
    pub fn set_analog_pin(&mut self, pin: u8, volts: Float) {
        let (port, channel) = pin_port(pin);
        assert_eq!(port, "C", "pin {} is not an analog input", pin);
        self.atmega328p.set_adc_channel(channel as usize, volts);
    }

    /// What the board drives onto an Arduino pin, for devices wired to it.
    pub fn pin_state(&self, pin: u8) -> PinState {
        let (port, bit) = pin_port(pin);
        self.atmega328p.port_pin_state(port, bit)
    }
}

#[cfg(test)]
mod nano_tests {
    use crate::nano::{ArduinoNano, pin_port};

    /// Arduino pin numbers run across PORTD, PORTB and then PORTC
    #[test]
    fn pin_numbering() {
        assert_eq!(pin_port(0), ("D", 0));
        assert_eq!(pin_port(7), ("D", 7));
        assert_eq!(pin_port(8), ("B", 0));
        assert_eq!(pin_port(13), ("B", 5)); // the built-in LED
        assert_eq!(pin_port(14), ("C", 0)); // A0
        assert_eq!(pin_port(19), ("C", 5)); // A5
    }

    /// A pin driven from the outside reads back through the board
    #[test]
    fn drive_pin() {
        // Arrange
        let mut nano = ArduinoNano::new("");

        // Act
        nano.set_pin(13, true);

        // Assert
        assert!(nano.digital_read(13));
        assert!(!nano.digital_read(12));
    }
}
