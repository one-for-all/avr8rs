use crate::{
    Float,
    atmega328p::{ATMega328P, DEFAULT_FREQ},
    peripheral::i2c::bus::I2CBus,
};

pub struct ArduinoNano {
    pub atmega328p: ATMega328P,
}

impl ArduinoNano {
    pub fn new(hex: &str) -> Self {
        Self {
            atmega328p: ATMega328P::new(hex, DEFAULT_FREQ),
        }
    }

    pub fn step(&mut self, dt: Float, mut i2c_bus: Option<&mut I2CBus>) {
        let steps = (dt * DEFAULT_FREQ as Float) as usize;
        for _ in 0..steps {
            self.atmega328p.step(i2c_bus.as_deref_mut());
        }
    }
}
