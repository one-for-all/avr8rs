# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## What this is

An ATmega328P (Arduino Uno/Nano) emulator in Rust — CPU, memory-mapped peripherals, interrupts — plus simulations of devices wired to the board (stepper motor + driver, AS5600 encoder). Apart from the motor/encoder models, it started as a Rust rewrite of [AVR8js](https://github.com/wokwi/avr8js).

**The ATmega328P datasheet is the ultimate reference.** When behaviour is in question — a register bit, an interrupt's timing, what a peripheral does on a given write — settle it against the datasheet, and make the code match the chip. AVR8js is a useful second opinion on how something was implemented, not an authority on what is correct: where the two disagree, the datasheet wins and the divergence is worth a comment.

Consumed as a path dependency by sibling crates (`../simulator`, `../gibbon-electronics`, `../furuta`), so public API changes ripple outward.

## Commands

```bash
cargo test --lib -- --nocapture         # all unit tests (79 at last count)
cargo test --lib timer_tests            # one module
cargo test --lib timer1_TCNT_16_bit_access -- --exact   # one test

./build_and_run.sh <name>               # compile arduino/<name>/<name>.ino with
                                        # arduino-cli (fqbn arduino:avr:uno) into
                                        # ./build, then `cargo run --example <name>`
```

Examples are end-to-end checks, not just demos: each `examples/<name>.rs` loads `build/<name>.ino.hex` and asserts on what the sketch did (usually the USART transcript). They need `arduino-cli` on PATH and a matching `[[example]]` entry in `Cargo.toml`. `cargo run --example <name>` alone works only if the hex is already in `build/`.

## Architecture

### Layers

```
program::load_hex   Intel-hex text -> Vec<u8> flash image
cpu::CPU            data memory (registers + I/O regs + SRAM), prog_mem,
                    cycle counter, pending interrupts, clock-event queue
atmega328p::ATMega328P  CPU + peripherals + the read/write hook maps
runner::AVRRunner   thin "step one instruction" wrapper
nano::ArduinoNano   board layer: Arduino pin numbers, step(dt) in seconds
encoder/, stepper/  device models that talk to the board over pins or the I2C bus
```

`CPU::data` is the whole AVR data space: registers r0–r31 at 0.., I/O registers above them (SREG at 95, SP at 93), SRAM after. Peripheral registers are just addresses in this array — which is why everything works through hooks.

### Memory-mapped I/O hooks

`ATMega328P` holds `read_hooks`/`write_hooks`: `HashMap<u16, Box<dyn Fn(&mut ATMega328P, ...)>>` keyed by register address. `read_data`/`write_data_with_mask` dispatch through them.

Two idioms that are easy to get wrong:

- A hook takes `&mut ATMega328P` but lives inside it, so dispatch does `remove_entry` → call → re-`insert`. Keep that shape when adding hooks; don't try to borrow the map while calling.
- A **write hook returning `true` means "handled"** — the value is *not* stored into `cpu.data`. Returning `false` lets the normal store happen. Getting this backwards silently drops or double-applies register writes.

Instructions reach memory through `ATMega328P::read_data`/`write_data` (hooked), and use `cpu.get_data`/`set_data` for the raw array (registers, SREG) where peripherals must not be triggered.

### Peripheral pattern

Each file in `src/peripheral/` follows the same shape, and new peripherals should:

1. A `const *_CONFIG` holding register addresses and interrupt vector addresses (e.g. `TIMER_1_CONFIG`, `USART0_CONFIG`, `PORTB_CONFIG`).
2. An `AVRxxx` struct with the peripheral's own state (things not representable as register bytes).
3. `add_*_hook(&self, hooks)` methods that register closures — they capture an index/config by value, never `self`.
4. An extra `impl ATMega328P` block **in the same file** for operations that need the whole chip (`count_timer`, `usart_receive`, `i2c_op`, `update_port`). This is deliberate: it keeps peripheral logic beside its registers while still being callable from hooks and clock events.

`ATMega328P::new` wires all of this up; a new peripheral needs a field, construction, and its `add_*` calls there.

### Clock events instead of per-cycle ticking

Nothing polls peripherals every cycle. They schedule callbacks with `cpu.add_clock_event(callback, cycles_from_now, event_type)` into a singly-linked list ordered by absolute cycle count (`CPU::next_clock_event`); `ATMega328P::tick` fires the head when `cycles` catches up. `clear_clock_event`/`update_clock_event` cancel or reschedule *by `AVRClockEventType`*, so each distinct in-flight activity needs its own variant — see `USART` vs `USARTReceive` in `clock.rs`, which are split precisely so cancelling one direction doesn't cancel the other.

Callback signature is `Fn(&mut ATMega328P, Option<&mut I2CBus>, bool, bool)` — the I2C bus is passed in from the caller rather than owned, because external devices on the bus live outside the chip.

### Interrupts

`AVRInterruptConfig` names an enable register/mask, a flag register/mask, and the vector address. `CPU::pending_interrupts` is indexed *by vector address*, and `next_interrupt` tracks the lowest pending address — lower address = higher priority, matching the hardware.

`constant: true` marks a level-triggered interrupt (only the external interrupt in LOW mode): it has no flag bit to raise, stays pending while the condition holds, and must not be cleared after the handler runs. Both `cpu.set_interrupt_flag` and `ATMega328P::tick` special-case it.

### Instruction execution

`instruction::avr_instruction` reads `prog_mem[pc]`, calls `instructions::decode` (a chain of mask comparisons), and runs a giant `match` arm per opcode. Each arm sets SREG (`data[95]`) inline with the `ternary!` macro; multi-cycle and 2-word instructions adjust `pc`/`cycles` themselves on top of the `pc += 1; cycles += 1` at the end of the function.

**Unknown opcodes panic** with the opcode in binary (`instruction not implemented: ...`). Adding one means: an `Instruction` variant, a `decode` mask arm (order matters — more specific masks first), and a match arm implementing it. Take the opcode encoding, the flags affected, and the cycle count from the instruction-set section of the datasheet; the existing arms carry the encoding in a comment (`/* SUBI, 0101 KKKK dddd KKKK */`) so it can be checked against the datasheet at a glance.

### Stepping and time

`ATMega328P::step()` executes **one instruction**, which may consume several cycles. Callers must not assume one cycle per step — read the `cpu.cycles` delta (the examples do this to drive per-cycle device models). `ArduinoNano::step(dt, ...)` accumulates a fractional `target_cycles` so instructions straddling a step boundary don't drift the clock.

### Pin model

`AVRIOPort` distinguishes what the chip drives from what the outside world drives: `set_pin`/`float_pin` set `external_drive` + `pin_value`, and `update_pin_register` recomputes the PIN register the firmware reads (honouring DDR, pull-ups via PORT, and open-collector outputs). Every path that can move a pin must go through `ATMega328P::update_port`, which recomputes PIN and hands the changed bits to the external/pin-change interrupts. `PinState` (`Low`/`High`/`Input`/`InputPullUp`) is the *outward* view, for device models; `port_pin_read` is the *inward* view, i.e. what `digitalRead` returns.

`nano::pin_port` maps Arduino pin numbers 0–19 onto ports D/B/C.

## Conventions

- `#![allow(non_snake_case)]` crate-wide: register names and datasheet identifiers keep their uppercase spelling (`UCSRA`, `TWCR`, `add_TCNT_read_hook`). Follow the datasheet, not Rust casing, for register-derived names.
- `Float` = `f64` alias (`lib.rs`) — use it in physical models rather than `f64` directly.
- Macros in `util.rs`: `ternary!(cond, a, b)` (nonzero-as-true, used heavily in SREG math), `assert_close!`, and `flog!` — use `flog!` instead of `println!` for anything that should also be visible under wasm.
- Tests live beside the code in `#[cfg(test)] mod <area>_tests`, written with `// Arrange` / `// Act` / `// Assert` comments. Peripheral tests drive a bare `ATMega328P::new("", DEFAULT_FREQ)` through `write_data` on real register addresses rather than calling internals.
- The crate builds as `cdylib` for wasm too: keep new code `wasm32`-safe, and gate host-only things like `plot` behind `#[cfg(not(target_arch = "wasm32"))]`.
- Commit messages are conventional-style lowercase (`feat:`, `fix:`, `refactor:`, `test:`).
