use crate::{atmega328p::ATMega328P, peripheral::i2c::bus::I2CBus};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum AVRClockEventType {
    /// Counting event of `ATMega328P::timers[index]`
    Count(usize),
    USART,
    /// A byte arriving on USART RX, kept apart from `USART` so that clearing
    /// one direction's pending event does not cancel the other's.
    USARTReceive,
    I2C,
    /// An ADC conversion finishing.
    ADC,
    EEPROMFinish,        // TODO(EEPROM): better naming
    EEPROMWriteComplete, // TODO(EEPROM): better naming
}

pub type AVRClockEventCallback = Box<dyn Fn(&mut ATMega328P, Option<&mut I2CBus>, bool, bool)>;

pub struct AVRClockEventEntry {
    pub cycles: u64,
    pub callback: AVRClockEventCallback,
    pub event_type: AVRClockEventType,
    pub next: Option<Box<AVRClockEventEntry>>,
}
