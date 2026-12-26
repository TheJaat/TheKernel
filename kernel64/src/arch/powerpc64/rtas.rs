//! RTAS's run-time calls (k171-2), beyond switching off (smp.rs): PCI
//! configuration space (pci.rs), interrupt sources (`ibm,set-xive`,
//! `ibm,int-on`: vty.rs, pci.rs), a PCI function's messages
//! (`ibm,change-msi`, `ibm,query-interrupt-source-number`: pci.rs), and
//! starting a CPU (smp.rs). Each call is a block of
//! big-endian cells (kernel64::ppc64::rtas_block), made in real mode and
//! big-endian by entry.rs's `rtas_call`, with interrupts off: RTAS is
//! not reentrant, and one block and stack serve every caller, under one
//! lock.

use kernel64::ppc64::{rtas, rtas_block, rtas_outputs, KERNEL_BASE, RTAS_CELLS};

use crate::irqlock::IrqLock;

/// The block and RTAS's stack: in the image, which real mode reaches at
/// its physical address.
#[repr(C, align(16))]
struct Place {
    block: [u32; RTAS_CELLS],
    stack: [u8; 4096],
}

static PLACE: IrqLock<Place> = IrqLock::new(Place { block: [0; RTAS_CELLS], stack: [0; 4096] });

/// The tokens the firmware gave, by name (0: not offered).
pub fn token(name: Token) -> u32 {
    let said = super::firmware::said();
    match name {
        Token::ReadPciConfig => said.read_pci_config,
        Token::WritePciConfig => said.write_pci_config,
        Token::SetXive => said.set_xive,
        Token::IntOn => said.int_on,
        Token::StartCpu => said.start_cpu,
        Token::QueryCpuStoppedState => said.query_cpu_stopped,
        Token::GetTimeOfDay => said.get_time_of_day,
        Token::ChangeMsi => said.change_msi,
        Token::QueryInterruptSource => said.query_interrupt_source,
    }
}

#[derive(Clone, Copy)]
pub enum Token {
    ReadPciConfig,
    WritePciConfig,
    SetXive,
    IntOn,
    StartCpu,
    QueryCpuStoppedState,
    GetTimeOfDay,
    ChangeMsi,
    QueryInterruptSource,
}

/// The date RTAS's `get-time-of-day` gives (the partition's clock, which
/// QEMU keeps as the host's), in seconds since 1970; None if there is no
/// such call or it fails.
pub fn unix_seconds() -> Option<u64> {
    let mut out = [0u32; 8];
    if call(Token::GetTimeOfDay, &[], &mut out)? != 0 {
        return None;
    }
    let date = kernel64::rtc::Date { year: out[1], month: out[2], day: out[3], hour: out[4], minute: out[5], second: out[6] };
    date.unix_seconds()
}

/// The run-time calls' lock, for a call made outside `call` (smp.rs's
/// power-off): held, no other CPU is in RTAS or can enter it. Tried for
/// a little over a second (a million tries a microsecond apart); None if
/// it stayed held. The caller has interrupts off already.
pub fn quiet() -> Option<impl Sized> {
    for _ in 0..1_000_000 {
        if let Some(guard) = PLACE.try_lock() {
            return Some(guard);
        }
        super::smp::delay_us(1);
    }
    None
}

/// Calls RTAS's `name` with `inputs`; its outputs into `outputs`, whose
/// first is the status. A busy answer is asked again (a bounded number
/// of times). None if the firmware gave no such call, or there is no
/// RTAS, or the block would not fit.
pub fn call(name: Token, inputs: &[u32], outputs: &mut [u32]) -> Option<i32> {
    let said = super::firmware::said();
    let token = token(name);
    if token == 0 || said.rtas_entry == 0 || outputs.is_empty() {
        return None;
    }
    let block = rtas_block(token, inputs, outputs.len())?;
    let mut place = PLACE.lock();
    for _ in 0..1000 {
        place.block = block;
        let address = (&raw const place.block) as u64 - KERNEL_BASE;
        let stack = ((&raw const place.stack) as u64 + 4096 - 112) - KERNEL_BASE;
        // SAFETY: the lock is held and IrqLock keeps interrupts off; RTAS
        // reads and writes only the block and its stack, both in the
        // image, and the firmware's own buffer (firmware.rs).
        unsafe { super::entry::rtas_call(address, said.rtas_entry, said.rtas_base, stack) };
        rtas_outputs(&place.block, inputs.len(), outputs);
        if !rtas::again(outputs[0] as i32) {
            break;
        }
    }
    Some(outputs[0] as i32)
}
