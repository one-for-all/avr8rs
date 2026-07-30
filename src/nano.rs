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
        let cycles = (dt * DEFAULT_FREQ as Float) as u32;
        let end_cycles = self.atmega328p.cpu.cycles + cycles;
        while self.atmega328p.cpu.cycles < end_cycles {
            self.atmega328p.step(i2c_bus.as_deref_mut());
        }
    }
}
