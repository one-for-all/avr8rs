//! Boots the four-legged sketch at `arduino/quadruped_walk` and checks it walks.
//!
//! `./build_and_run.sh quadruped_walk` compiles the sketch and runs this. It is
//! the end-to-end check on the ADC: `setup` calls
//! `randomSeed(analogRead(A0))`, and the Arduino core's `analogRead` spins on
//! ADSC until the conversion completes, so the sketch never reaches its banner
//! unless the converter actually finishes a conversion and clears the bit.
//!
//! The four servos are driven by the Servo library off Timer1, so watching the
//! hip pins move is also a check that the timer's compare interrupts fire.

use std::{
    fs::File,
    io::{BufReader, Read},
};

use avr8rs::{Float, nano::ArduinoNano, peripheral::port::PinState};

/// Signal pins per leg, in the sketch's order: LF, LB, RF, RB.
const LEG_PINS: [u8; 4] = [13, 19, 12, 3];
const SEED_PIN: u8 = 14; // A0

fn main() {
    let file = File::open("build/quadruped_walk.ino.hex").unwrap();
    let mut reader = BufReader::new(file);
    let mut buf: String = String::new();
    let _ = reader.read_to_string(&mut buf);

    let mut nano = ArduinoNano::new(&buf);

    // A floating pin on a real board reads noise; here A0 is held at a fixed
    // voltage, which is all `randomSeed` needs.
    nano.set_analog_pin(SEED_PIN, 1.7);

    // `setup` ramps the legs with `waitMs`, so the banner takes about a second
    // of simulated time to appear.
    run(&mut nano, 1.5);
    let booted = transcript(&nano);
    println!("after setup:\n{}", booted);

    // Walk forward, and watch the hip pins for pulses.
    nano.atmega328p.usart_receive(b"w");
    let pulses = run_watching_servos(&mut nano, 1.0);
    println!("servo edges while walking: {:?}", pulses);

    nano.atmega328p.usart_receive(b"s");
    run(&mut nano, 1.5);

    println!("transcript:\n{}", transcript(&nano));

    // The banner only prints if `analogRead` returned.
    assert!(booted.contains("switch on D2 toggles"));
    assert!(booted.contains("mode: stand"));

    // Every leg has to be pulsed by the Servo library, LB included -- it is on
    // A5, a pin the sketch drives digitally.
    for (leg, edges) in pulses.iter().enumerate() {
        assert!(*edges > 0, "leg {} never moved", leg);
    }

    assert!(transcript(&nano).contains("forward"));
    assert!(transcript(&nano).contains("mode: stand"));
}

fn transcript(nano: &ArduinoNano) -> String {
    String::from_utf8_lossy(&nano.atmega328p.usart.tx).to_string()
}

fn run(nano: &mut ArduinoNano, duration: Float) {
    let dt: Float = 1e-3;
    for _ in 0..(duration / dt) as usize {
        nano.step(dt, None);
    }
}

/// Counts the edges on each servo pin over `duration`, stepping finely enough
/// to catch the Servo library's 0.5-2.5 ms pulses.
fn run_watching_servos(nano: &mut ArduinoNano, duration: Float) -> [usize; 4] {
    let dt: Float = 1e-5;
    let mut edges = [0usize; 4];
    let mut last = LEG_PINS.map(|pin| high(nano, pin));

    for _ in 0..(duration / dt) as usize {
        nano.step(dt, None);
        for (i, &pin) in LEG_PINS.iter().enumerate() {
            let now = high(nano, pin);
            if now != last[i] {
                edges[i] += 1;
                last[i] = now;
            }
        }
    }
    edges
}

fn high(nano: &ArduinoNano, pin: u8) -> bool {
    matches!(nano.pin_state(pin), PinState::High)
}
