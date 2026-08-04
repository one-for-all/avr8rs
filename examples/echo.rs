//! Types at `arduino/echo` and prints what it says back.
//!
//! `./build_and_run.sh echo` compiles the sketch and runs this. It is the
//! end-to-end check on `ATMega328P::usart_receive`: the sketch reads through
//! the Arduino core's `HardwareSerial`, so the bytes only reach it if the RX
//! Complete interrupt fires at the right vector with the byte in UDR.

use std::{
    fs::File,
    io::{BufReader, Read},
};

use avr8rs::runner::AVRRunner;

fn main() {
    let file = File::open("build/echo.ino.hex").unwrap();
    let mut reader = BufReader::new(file);
    let mut buf: String = String::new();
    let _ = reader.read_to_string(&mut buf);

    let mut runner = AVRRunner::new(&buf);

    let hz = 16e6; // 16 MHz
    let dt = 1. / hz;
    // Long enough for the sketch to boot, and for two lines to arrive at 9600
    // baud (about 1 ms a character) and be echoed.
    let final_time = 0.2;
    let n_steps = (final_time / dt) as usize;

    let mut sent = false;
    let mut s = 0;
    while s < n_steps {
        let cycles = runner.atmega328p.cpu.cycles;
        runner.step(None);
        s += (runner.atmega328p.cpu.cycles - cycles) as usize;

        // Type at it once it has had time to run `Serial.begin`. Sending
        // earlier would work too -- the bytes would wait for the receiver --
        // but this is what a person at a serial monitor does.
        if !sent && s > 100_000 {
            runner.atmega328p.usart_receive(b"hello\nworld\n");
            sent = true;
        }
    }

    println!(
        "transcript:\n{}",
        String::from_utf8_lossy(&runner.atmega328p.usart.tx)
    );
}
