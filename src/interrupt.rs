use crate::cpu::CPU;

pub const MAX_INTERRUPTS: usize = 128; // Enough for ATMega2560

#[derive(Clone, Copy)]
pub struct AVRInterruptConfig {
    pub address: u8,
    pub enable_register: u16,
    pub enable_mask: u8,
    pub flag_register: u16,
    pub flag_mask: u8,
    pub inverse_flag: bool,

    /// Whether the interrupt is level-triggered rather than edge-triggered: it
    /// stays pending while its condition holds, so running the handler does not
    /// clear it and it fires again as soon as interrupts are re-enabled. Only
    /// an external interrupt set to the low-level mode works this way.
    pub constant: bool,
}

pub fn avr_interrupt(cpu: &mut CPU, addr: u8) {
    let sp = cpu.get_data_u16(93);
    cpu.set_data(sp, (cpu.pc & 0xff) as u8);
    cpu.set_data(sp - 1, ((cpu.pc >> 8) & 0xff) as u8);
    if cpu.pc_22_bits {
        cpu.set_data(sp - 2, ((cpu.pc >> 16) & 0xff) as u8);
    }
    cpu.set_data_u16(93, sp - (if cpu.pc_22_bits { 3 } else { 2 }));
    cpu.data[95] &= 0x7f; // clear global interrupt flag
    cpu.cycles += 2;
    cpu.pc = addr as u32;
}
