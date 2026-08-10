//! Presses the button the sketch at `arduino/interrupt` is counting, and checks
//! that its interrupt handler ran once per press -- and stopped once the sketch
//! detached it.
//!
//! `./build_and_run.sh interrupt` compiles the sketch and runs this. It is the
//! end-to-end check on the port's external interrupt: the sketch arms it
//! through the Arduino core's `attachInterrupt`, so the count only moves if a
//! falling edge on the pin raises INT0 and the chip takes its vector.

use std::{
    fs::File,
    io::{BufReader, Read},
};

use avr8rs::{Float, nano::ArduinoNano};

const BUTTON_PIN: u8 = 2;

fn main() {
    let file = File::open("build/interrupt.ino.hex").unwrap();
    let mut reader = BufReader::new(file);
    let mut buf: String = String::new();
    let _ = reader.read_to_string(&mut buf);

    let mut nano = ArduinoNano::new(&buf);

    // Let the sketch boot and run `attachInterrupt`.
    run(&mut nano, 0.05);

    // Press the button five times. The sketch counts the first three and then
    // detaches the interrupt, so the last two should go unnoticed.
    for _ in 0..5 {
        nano.set_pin(BUTTON_PIN, false); // pressed: the button pulls the pin down
        run(&mut nano, 0.03);
        nano.float_pin(BUTTON_PIN); // released: the pull-up takes it back up
        run(&mut nano, 0.03);
    }

    let transcript = String::from_utf8_lossy(&nano.atmega328p.usart.tx).into_owned();
    println!("transcript:\n{}", transcript);

    for count in 1..=3 {
        assert!(transcript.contains(&format!("presses: {}", count)));
    }
    assert!(transcript.contains("detached"));
    assert!(!transcript.contains("presses: 4"));
}

fn run(nano: &mut ArduinoNano, duration: Float) {
    let dt: Float = 1e-3;
    let n_steps = (duration / dt) as usize;
    for _ in 0..n_steps {
        nano.step(dt, None);
    }
}
