use crate::{
    Float,
    atmega328p::{ATMega328P, DEFAULT_FREQ},
    peripheral::i2c::bus::I2CBus,
};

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
}
