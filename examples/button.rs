//! Presses the button the sketch at `arduino/button` is watching, and checks
//! that the LED follows it.
//!
//! `./build_and_run.sh button` compiles the sketch and runs this. It is the
//! end-to-end check on `ArduinoNano::set_pin`: the sketch reads the pin through
//! the Arduino core's `digitalRead`, so it only reacts if the port's PIN
//! register carries the level driven onto the pin, and only reads the button as
//! released if the internal pull-up holds the pin high once nothing drives it.

use std::{
    fs::File,
    io::{BufReader, Read},
};

use avr8rs::{Float, nano::ArduinoNano, peripheral::port::PinState};

const BUTTON_PIN: u8 = 2;
const LED_PIN: u8 = 13;

fn main() {
    let file = File::open("build/button.ino.hex").unwrap();
    let mut reader = BufReader::new(file);
    let mut buf: String = String::new();
    let _ = reader.read_to_string(&mut buf);

    let mut nano = ArduinoNano::new(&buf);

    let dt: Float = 1e-3;

    // Let the sketch boot and run `pinMode`, with the button left alone: the
    // pull-up should hold it high, which the sketch reads as released.
    run(&mut nano, 0.05, dt);
    let released = nano.pin_state(LED_PIN);
    println!("button untouched -> LED {:?}", released);

    // Press it: the button shorts the pin to ground.
    nano.set_pin(BUTTON_PIN, false);
    run(&mut nano, 0.01, dt);
    let pressed = nano.pin_state(LED_PIN);
    println!("button pressed   -> LED {:?}", pressed);

    // Release it, leaving the pin to the pull-up again.
    nano.float_pin(BUTTON_PIN);
    run(&mut nano, 0.01, dt);
    let released_again = nano.pin_state(LED_PIN);
    println!("button released  -> LED {:?}", released_again);

    println!(
        "transcript:\n{}",
        String::from_utf8_lossy(&nano.atmega328p.usart.tx)
    );

    assert!(matches!(released, PinState::Low));
    assert!(matches!(pressed, PinState::High));
    assert!(matches!(released_again, PinState::Low));
}

fn run(nano: &mut ArduinoNano, duration: Float, dt: Float) {
    let n_steps = (duration / dt) as usize;
    for _ in 0..n_steps {
        nano.step(dt, None);
    }
}
