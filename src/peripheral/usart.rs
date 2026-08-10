use std::collections::HashMap;

use crate::{
    atmega328p::{ATMega328P, PeripheralMemoryReadHook, PeripheralMemoryWriteHook},
    flog,
    interrupt::AVRInterruptConfig,
    ternary,
};

// Register consts
pub const UCSRA_RXC: u8 = 0x80; // USART Receive Complete, 1 << 7
pub const UCSRA_TXC: u8 = 0x40; // USART Transmit Complete, 1 << 6
const UCSRA_UDRE: u8 = 0x20; // USART Data Register Empty
pub const UCSRA_U2X: u8 = 0x2; // Double the USART Transmission Speed
const UCSRB_RXCIE: u8 = 0x80; // RX Complete Interrupt Enable
const UCSRB_TXCIE: u8 = 0x40; // TX Complete Interrupt Enable
const UCSRB_UDRIE: u8 = 0x20; // USART Data Register Empty Interrupt Enable
pub const UCSRB_RXEN: u8 = 0x10; // Receiver Enable
pub const UCSRB_TXEN: u8 = 0x8; // Transmitter Enable
const UCSRB_UCSZ2: u8 = 1 << 2; // Character Size 2
const UCSRC_UPM1: u8 = 0x20; // Parity Mode 1
const UCSRC_USBS: u8 = 0x8; // Stop Bit Select
const UCSRC_UCSZ1: u8 = 0x4; // Character Size 1
const UCSRC_UCSZ0: u8 = 0x2; // Character Size 0

#[allow(non_snake_case)]
pub struct USARTConfig {
    pub data_register_empty_interrupt: u8, // interrupt hander address on data register empty
    pub tx_complete_interrupt: u8, // interrupt hander address on transmit complete for a frame
    pub rx_complete_interrupt: u8, // interrupt hander address on receive complete for a frame

    pub UCSRA: u8, // register A address
    pub UCSRB: u8, // B address
    pub UCSRC: u8, // C address
    pub UBRRL: u8, // Baud rate (low bits) register address
    pub UBRRH: u8, // Baud rate (high bits) register address
    pub UDR: u8,   // Data register address
}

pub const USART0_CONFIG: USARTConfig = USARTConfig {
    data_register_empty_interrupt: 0x26,
    tx_complete_interrupt: 0x28,
    rx_complete_interrupt: 0x24,
    UCSRA: 0xc0,
    UCSRB: 0xc1,
    UCSRC: 0xc2,
    UBRRL: 0xc4,
    UBRRH: 0xc5,
    UDR: 0xc6,
};

/// Note: only the Asynchronous mode is implemented
pub struct AVRUSART {
    pub config: USARTConfig,
    pub freq_hz: usize, // clock frequency

    pub udre: AVRInterruptConfig,
    pub txc: AVRInterruptConfig,
    pub rxc: AVRInterruptConfig,

    pub buf: Vec<u8>, // buffer for string outputs

    /// Everything the program has transmitted, kept whole.
    ///
    /// `buf` is a line buffer -- it is emptied every newline, once the line has
    /// been logged -- so it cannot serve as a transcript. A host that shows a
    /// serial monitor reads this instead, and is responsible for trimming it if
    /// it does not want it to grow for the life of the program.
    pub tx: Vec<u8>,

    /// Bytes the host has sent that have not reached the program yet, oldest
    /// first.
    ///
    /// Filled by [`ATMega328P::usart_receive`] and drained one character time
    /// apart, so a line pasted in at once arrives at the configured baud rate
    /// rather than all inside a single instruction. Bytes sent before the
    /// program enables the receiver wait here instead of being dropped --
    /// nothing types at a board that has not run `Serial.begin` yet on purpose.
    pub rx: Vec<u8>,

    /// Whether a character is currently on the wire, i.e. a delivery is already
    /// scheduled. Only one is in flight at a time; the rest of `rx` waits.
    pub receiving: bool,
}

impl AVRUSART {
    pub fn new(config: USARTConfig, freq_hz: usize) -> Self {
        let urde = AVRInterruptConfig {
            address: config.data_register_empty_interrupt,
            flag_register: config.UCSRA as u16,
            flag_mask: UCSRA_UDRE,
            enable_register: config.UCSRB as u16,
            enable_mask: UCSRB_UDRIE,
            inverse_flag: false,
            constant: false,
        };
        let txc = AVRInterruptConfig {
            address: config.tx_complete_interrupt,
            flag_register: config.UCSRA as u16,
            flag_mask: UCSRA_TXC,
            enable_register: config.UCSRB as u16,
            enable_mask: UCSRB_TXCIE,
            inverse_flag: false,
            constant: false,
        };
        let rxc = AVRInterruptConfig {
            address: config.rx_complete_interrupt,
            flag_register: config.UCSRA as u16,
            flag_mask: UCSRA_RXC,
            enable_register: config.UCSRB as u16,
            enable_mask: UCSRB_RXCIE,
            inverse_flag: false,
            constant: false,
        };
        Self {
            config,
            freq_hz,
            udre: urde,
            txc,
            rxc,
            buf: Vec::new(),
            tx: Vec::new(),
            rx: Vec::new(),
            receiving: false,
        }
    }

    /// USART Control and Status Register handler
    pub fn add_ucsrb_handler(&self, write_hooks: &mut HashMap<u16, PeripheralMemoryWriteHook>) {
        write_hooks.insert(
            self.config.UCSRB as u16,
            Box::new(|atmega, value, old_value, _, _| {
                atmega.cpu.update_interrupt_enable(atmega.usart.rxc, value);
                atmega.cpu.update_interrupt_enable(atmega.usart.udre, value);
                atmega.cpu.update_interrupt_enable(atmega.usart.txc, value);
                if value & UCSRB_RXEN == 0 && old_value & UCSRB_RXEN != 0 {
                    // Switching the receiver off drops whatever it was holding
                    let rxc = atmega.usart.rxc;
                    atmega.cpu.clear_interrupt(&rxc, true);
                }
                if value & UCSRB_TXEN != 0 && old_value & UCSRB_TXEN == 0 {
                    // Enabling the transmission - mark UDR as empty
                    atmega.cpu.set_interrupt_flag(atmega.usart.udre);
                }
                atmega.cpu.data[atmega.usart.config.UCSRB as usize] = value;
                // cpu.onConfigurationChange

                if value & UCSRB_RXEN != 0 && old_value & UCSRB_RXEN == 0 {
                    // The receiver is on now, so anything sent while it was off
                    // -- typed before `Serial.begin` ran -- can start arriving.
                    // It has to happen after the write lands: the delay before
                    // the first byte is read off the baud rate registers.
                    atmega.usart_receive_next();
                }

                true
            }),
        );
    }

    pub fn add_udr_handler(&self, write_hooks: &mut HashMap<u16, PeripheralMemoryWriteHook>) {
        write_hooks.insert(
            self.config.UDR as u16,
            Box::new(|atmega, value, _, _, _| {
                atmega.usart.buf.push(value);
                atmega.usart.tx.push(value);
                if value == b'\n' || value == b'\r' {
                    if atmega.usart.buf.len() > 1 {
                        // ignore "\r" left from"\n\r"
                        flog!(
                            "{}",
                            str::from_utf8(&atmega.usart.buf)
                                .unwrap()
                                .replace("\n", "")
                                .replace("\r", "")
                        );
                    }
                    atmega.usart.buf = Vec::new();
                }

                atmega.cpu.add_clock_event(
                    Box::new(|atmega: &mut ATMega328P, _, _, _| {
                        atmega.cpu.set_interrupt_flag(atmega.usart.udre);
                        atmega.cpu.set_interrupt_flag(atmega.usart.txc);
                    }),
                    atmega.usart_cycles_per_char(),
                    crate::clock::AVRClockEventType::USART,
                );
                let txc = atmega.usart.txc.clone();
                atmega.cpu.clear_interrupt(&txc, true);
                let urde = atmega.usart.udre.clone();
                atmega.cpu.clear_interrupt(&urde, true);

                false
            }),
        );
    }

    /// Reading UDR takes the received byte out of the receiver.
    ///
    /// The byte itself is already sitting in the data register -- delivery put
    /// it there -- so this is about the side effects: RX Complete goes away
    /// (which is what a sketch polling `UCSRA & RXC` waits on, the interrupt
    /// having been cleared for it when its handler ran), and the next byte on
    /// the wire may start arriving.
    pub fn add_udr_read_hook(&self, read_hooks: &mut HashMap<u16, PeripheralMemoryReadHook>) {
        read_hooks.insert(
            self.config.UDR as u16,
            Box::new(|atmega, addr| {
                let data = atmega.cpu.get_data(addr);
                let rxc = atmega.usart.rxc;
                atmega.cpu.clear_interrupt(&rxc, true);
                atmega.usart_receive_next();
                data
            }),
        );
    }

    pub fn stop_bits(&self, data: &Vec<u8>) -> usize {
        ternary!(data[self.config.UCSRC as usize] & UCSRC_USBS, 2, 1)
    }

    pub fn bits_per_char(&self, data: &Vec<u8>) -> usize {
        let ucsz: u8 = ((data[self.config.UCSRC as usize] & (UCSRC_UCSZ1 | UCSRC_UCSZ0)) >> 1)
            | (data[self.config.UCSRB as usize] & UCSRB_UCSZ2);
        match ucsz {
            0 => 5,
            1 => 6,
            2 => 7,
            3 => 8,
            7 => 9,
            _ => panic!("invalid bits per char"),
        }
    }

    #[allow(non_snake_case)]
    pub fn UBRR(&self, data: &Vec<u8>) -> usize {
        let UBRRH = self.config.UBRRH;
        let UBRRL = self.config.UBRRL;
        (data[UBRRH as usize] as usize) << 8 | data[UBRRL as usize] as usize
    }

    pub fn multiplier(&self, data: &Vec<u8>) -> usize {
        ternary!(data[self.config.UCSRA as usize] & UCSRA_U2X, 8, 16)
    }

    pub fn parity_enabled(&self, data: &Vec<u8>) -> bool {
        data[self.config.UCSRC as usize] & UCSRC_UPM1 != 0
    }

    pub fn baud_rate(&self, data: &Vec<u8>) -> usize {
        self.freq_hz / (self.multiplier(data) * (1 + self.UBRR(data)))
    }

    pub fn cycles_per_char(&self, data: &Vec<u8>) -> usize {
        let symbols_per_char = 1
            + self.bits_per_char(data)
            + if self.parity_enabled(data) { 1 } else { 0 }
            + self.stop_bits(data);
        (self.UBRR(data) + 1) * self.multiplier(data) * symbols_per_char
    }
}

/// Receiving over USART
impl ATMega328P {
    /// Send `bytes` to the program, as a serial monitor's input box does.
    ///
    /// They queue behind anything still arriving and are handed over one
    /// character time apart, so a whole line pasted in takes as long to arrive
    /// as the baud rate says it should -- long enough for the program to read
    /// each byte out before the next lands on top of it.
    pub fn usart_receive(&mut self, bytes: &[u8]) {
        self.usart.rx.extend_from_slice(bytes);
        self.usart_receive_next();
    }

    /// Put the next queued byte on the wire, if the receiver is free to take it.
    ///
    /// Called whenever that might have changed: a byte was sent, the program
    /// read the last one, the receiver was switched on, or a delivery finished.
    pub(crate) fn usart_receive_next(&mut self) {
        if self.usart.receiving || self.usart.rx.is_empty() {
            return;
        }
        if self.cpu.get_data(self.usart.config.UCSRB as u16) & UCSRB_RXEN == 0 {
            return;
        }

        self.usart.receiving = true;
        self.cpu.add_clock_event(
            Box::new(|atmega: &mut ATMega328P, _, _, _| {
                atmega.usart.receiving = false;
                if !atmega.usart.rx.is_empty() {
                    let byte = atmega.usart.rx.remove(0);
                    let udr = atmega.usart.config.UDR as u16;
                    atmega.cpu.set_data(udr, byte);
                    atmega.cpu.set_interrupt_flag(atmega.usart.rxc);
                }
                atmega.usart_receive_next();
            }),
            self.usart_cycles_per_char(),
            crate::clock::AVRClockEventType::USARTReceive,
        );
    }
}

/// USART settings access methods
impl ATMega328P {
    pub fn usart_stop_bits(&self) -> usize {
        self.usart.stop_bits(&self.cpu.data)
    }

    pub fn usart_bits_per_char(&self) -> usize {
        self.usart.bits_per_char(&self.cpu.data)
    }

    pub fn usart_parity_enabled(&self) -> bool {
        self.usart.parity_enabled(&self.cpu.data)
    }

    pub fn usart_baud_rate(&self) -> usize {
        self.usart.baud_rate(&self.cpu.data)
    }

    pub fn usart_cycles_per_char(&self) -> u64 {
        self.usart.cycles_per_char(&self.cpu.data) as u64
    }
}

#[cfg(test)]
mod usart_tests {
    use crate::{
        atmega328p::{ATMega328P, DEFAULT_FREQ},
        peripheral::usart::{
            UCSRA_RXC, UCSRA_TXC, UCSRA_U2X, UCSRA_UDRE, UCSRB_RXCIE, UCSRB_RXEN, UCSRB_TXCIE,
            UCSRB_TXEN, UCSRB_UCSZ2, UCSRB_UDRIE, UCSRC_UCSZ0, UCSRC_UCSZ1, UCSRC_USBS,
            USART0_CONFIG,
        },
    };

    /// A board configured the way `Serial.begin(9600)` leaves one: 8N1, and the
    /// receiver on with its interrupt enabled.
    fn listening() -> ATMega328P {
        let mut atmega = ATMega328P::new("", DEFAULT_FREQ);
        atmega.write_data(USART0_CONFIG.UCSRC as u16, UCSRC_UCSZ0 | UCSRC_UCSZ1);
        atmega.write_data(USART0_CONFIG.UBRRH as u16, 0);
        atmega.write_data(USART0_CONFIG.UBRRL as u16, 103); // 16e6 / (16 * 104) = 9615
        atmega.write_data(
            USART0_CONFIG.UCSRB as u16,
            UCSRB_RXEN | UCSRB_RXCIE | UCSRB_TXEN,
        );
        atmega
    }

    /// Run out the character time a byte spends arriving.
    fn wait_for_a_char(atmega: &mut ATMega328P) {
        atmega.cpu.cycles += atmega.usart_cycles_per_char();
        atmega.tick(None);
    }

    /// TX Complete Interrupt Enable bit
    #[test]
    #[allow(non_snake_case)]
    fn TXCIE_trigger() {
        // Arrange
        let mut atmega = ATMega328P::new("", DEFAULT_FREQ);
        let cycles: u64 = 1_000_000;

        // Act
        atmega.write_data(USART0_CONFIG.UCSRB as u16, UCSRB_TXCIE | UCSRB_TXEN);
        atmega.write_data(USART0_CONFIG.UDR as u16, 0x61);
        atmega.cpu.set_sreg(1 << 7);
        atmega.cpu.cycles = cycles;
        atmega.tick(None);

        // Assert
        assert_eq!(atmega.cpu.pc, USART0_CONFIG.tx_complete_interrupt as u32);
        assert_eq!(atmega.cpu.cycles, cycles + 2);
        assert_eq!(atmega.cpu.data[USART0_CONFIG.UCSRA as usize] & UCSRA_TXC, 0); // bit cleared after handling interrupt
    }

    /// Not trigger TX Complete interrrupt if UDR is not written to
    #[test]
    #[allow(non_snake_case)]
    fn TXCIE_no_trigger_if_no_data() {
        // Arrange
        let mut atmega = ATMega328P::new("", DEFAULT_FREQ);

        // Act
        atmega.write_data(USART0_CONFIG.UCSRB as u16, UCSRB_TXCIE | UCSRB_TXEN);
        atmega.cpu.set_sreg(1 << 7);
        atmega.tick(None);

        // Assert
        assert_eq!(atmega.cpu.pc, 0);
        assert_eq!(atmega.cpu.cycles, 0);
    }

    /// Not trigger any interrupts if interrupts disabled
    #[test]
    fn interrupts_disabled() {
        // Arrange
        let mut atmega = ATMega328P::new("", DEFAULT_FREQ);
        let cycles = 1_000_000;

        // Act
        atmega.write_data(USART0_CONFIG.UCSRB as u16, UCSRB_UDRIE | UCSRB_TXEN);
        atmega.write_data(USART0_CONFIG.UDR as u16, 0x61);
        atmega.cpu.set_sreg(0); // disable interrupts
        atmega.cpu.cycles = cycles;
        atmega.tick(None);

        // Assert
        assert_eq!(atmega.cpu.pc, 0);
        assert_eq!(atmega.cpu.cycles, cycles);
        assert_eq!(
            atmega.cpu.data[USART0_CONFIG.UCSRA as usize],
            UCSRA_TXC | UCSRA_UDRE
        );
    }

    /// Calculate the correct baud rate from UBRR (USART Baud Rate Register)
    #[test]
    #[allow(non_snake_case)]
    fn UBRR() {
        // Arrange
        let mut atmega = ATMega328P::new("", 11059200);
        atmega.write_data(USART0_CONFIG.UBRRH as u16, 0);
        atmega.write_data(USART0_CONFIG.UBRRL as u16, 5);

        // Act/Assert
        assert_eq!(atmega.usart_baud_rate(), 115200); // 11059200 / (16 * (1 + 5))
    }

    /// Calculate the correct baud rate in double-speed mode
    #[test]
    #[allow(non_snake_case)]
    fn UBRR_double_speed() {
        // Arrange
        let mut atmega = ATMega328P::new("", 16_000_000);
        atmega.write_data(USART0_CONFIG.UBRRH as u16, 3);
        atmega.write_data(USART0_CONFIG.UBRRL as u16, 64);
        atmega.write_data(USART0_CONFIG.UCSRA as u16, UCSRA_U2X);

        // Act/Assert
        assert_eq!(atmega.usart_baud_rate(), 2400); // 16000000 / (8 * (1 + 768 + 64]))
    }

    #[test]
    fn bits_per_char() {
        // Arrange
        let mut atmega = ATMega328P::new("", DEFAULT_FREQ);

        // Act/Assert
        atmega.write_data(USART0_CONFIG.UCSRC as u16, 0);
        assert_eq!(atmega.usart_bits_per_char(), 5);
        atmega.write_data(USART0_CONFIG.UCSRC as u16, UCSRC_UCSZ0);
        assert_eq!(atmega.usart_bits_per_char(), 6);
        atmega.write_data(USART0_CONFIG.UCSRC as u16, UCSRC_UCSZ1);
        assert_eq!(atmega.usart_bits_per_char(), 7);
        atmega.write_data(USART0_CONFIG.UCSRC as u16, UCSRC_UCSZ0 | UCSRC_UCSZ1);
        assert_eq!(atmega.usart_bits_per_char(), 8);
        atmega.write_data(USART0_CONFIG.UCSRC as u16, UCSRC_UCSZ0 | UCSRC_UCSZ1);
        atmega.write_data(USART0_CONFIG.UCSRB as u16, UCSRB_UCSZ2);
        assert_eq!(atmega.usart_bits_per_char(), 9);
    }

    /// A sent byte lands in UDR a character time later, with RX Complete set
    /// and its interrupt queued.
    #[test]
    fn receive_a_byte() {
        // Arrange
        let mut atmega = listening();

        // Act
        atmega.usart_receive(b"A");

        // Assert: nothing has arrived yet -- it is still on the wire
        assert_eq!(atmega.cpu.data[USART0_CONFIG.UCSRA as usize] & UCSRA_RXC, 0);

        // Act
        wait_for_a_char(&mut atmega);

        // Assert
        assert_eq!(atmega.cpu.data[USART0_CONFIG.UDR as usize], b'A');
        assert_ne!(atmega.cpu.data[USART0_CONFIG.UCSRA as usize] & UCSRA_RXC, 0);
        assert_eq!(
            atmega.cpu.next_interrupt,
            USART0_CONFIG.rx_complete_interrupt as i16
        );
    }

    /// A line arrives one byte at a time, each one waiting for the program to
    /// read the one before it out of UDR.
    #[test]
    fn receive_a_line_in_order() {
        // Arrange
        let mut atmega = listening();
        atmega.usart_receive(b"hi");

        // Act/Assert
        wait_for_a_char(&mut atmega);
        assert_eq!(atmega.read_data(USART0_CONFIG.UDR as u16), b'h');
        // Reading it clears RX Complete, and the next byte is not there yet
        assert_eq!(atmega.cpu.data[USART0_CONFIG.UCSRA as usize] & UCSRA_RXC, 0);

        wait_for_a_char(&mut atmega);
        assert_eq!(atmega.read_data(USART0_CONFIG.UDR as u16), b'i');
        assert!(atmega.usart.rx.is_empty());
    }

    /// Bytes sent before `Serial.begin` wait for the receiver rather than being
    /// dropped -- a serial monitor is open before the sketch has booted.
    #[test]
    fn receive_before_the_receiver_is_enabled() {
        // Arrange
        let mut atmega = ATMega328P::new("", DEFAULT_FREQ);
        atmega.write_data(USART0_CONFIG.UCSRC as u16, UCSRC_UCSZ0 | UCSRC_UCSZ1);

        // Act
        atmega.usart_receive(b"A");
        atmega.cpu.cycles += 100_000;
        atmega.tick(None);

        // Assert: still queued, since nothing is listening
        assert_eq!(atmega.usart.rx, b"A");
        assert_eq!(atmega.cpu.data[USART0_CONFIG.UCSRA as usize] & UCSRA_RXC, 0);

        // Act
        atmega.write_data(USART0_CONFIG.UCSRB as u16, UCSRB_RXEN);
        wait_for_a_char(&mut atmega);

        // Assert
        assert_eq!(atmega.cpu.data[USART0_CONFIG.UDR as usize], b'A');
        assert_ne!(atmega.cpu.data[USART0_CONFIG.UCSRA as usize] & UCSRA_RXC, 0);
    }

    /// With the RX interrupt disabled, the flag is still there to be polled.
    #[test]
    fn receive_without_the_interrupt() {
        // Arrange
        let mut atmega = ATMega328P::new("", DEFAULT_FREQ);
        atmega.write_data(USART0_CONFIG.UCSRC as u16, UCSRC_UCSZ0 | UCSRC_UCSZ1);
        atmega.write_data(USART0_CONFIG.UCSRB as u16, UCSRB_RXEN);

        // Act
        atmega.usart_receive(b"A");
        wait_for_a_char(&mut atmega);

        // Assert
        assert_ne!(atmega.cpu.data[USART0_CONFIG.UCSRA as usize] & UCSRA_RXC, 0);
        assert_eq!(atmega.cpu.next_interrupt, -1);
        assert_eq!(atmega.read_data(USART0_CONFIG.UDR as u16), b'A');
        assert_eq!(atmega.cpu.data[USART0_CONFIG.UCSRA as usize] & UCSRA_RXC, 0);
    }

    #[test]
    fn stop_bits() {
        // Arrange
        let mut atmega = ATMega328P::new("", DEFAULT_FREQ);

        // Act/Assert
        atmega.write_data(USART0_CONFIG.UCSRC as u16, 0);
        assert_eq!(atmega.usart_stop_bits(), 1);
        atmega.write_data(USART0_CONFIG.UCSRC as u16, UCSRC_USBS);
        assert_eq!(atmega.usart_stop_bits(), 2);
    }
}
