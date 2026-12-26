//! The TPM, handed to init (tpmd-1, K182): ACPI's TPM2 table read
//! (kernel64::tpm2), and a TPM with the FIFO interface - or the CRB
//! interface (tpm-crb-1), whose registers and buffers are in the same
//! page - sent to init as "tpm": an `MmioDeviceInfo` of its registers
//! and a device handle that gives those registers and nothing else
//! (`device::Bus::Fixed`). init grants it to `tpmd` alone, which tells
//! the two interfaces apart by the page's INTF_ID. A message of its own,
//! not "mmio": no virtio driver is ever offered it (MaK-WSL's 302).

use alloc::sync::Arc;

use kernel64::acpi::Acpi;
use kernel64::cap::Rights;
use kernel64::tpm2::{self, Tpm2};

use crate::device::{Bus, Device};
use crate::ipc::{self, Object};

pub fn offer(to_init: &Object, rsdp: u64) {
    let memory = crate::mm::DirectMap;
    let Ok(table) = Acpi::new(&memory, rsdp).and_then(|acpi| acpi.find(&memory, b"TPM2")) else {
        return kprintln!("[tpm] no TPM2 table: no TPM");
    };
    let parsed = tpm2::parse(&table.bytes);
    let interface = match parsed {
        Ok(Tpm2::Crb { control, .. }) => alloc::format!("the CRB interface (control area {control:#x})"),
        _ => alloc::string::String::from("the FIFO interface"),
    };
    match parsed {
        Ok(Tpm2::Tis { base, size } | Tpm2::Crb { base, size, .. }) => {
            let info = abi::MmioDeviceInfo { device: 0, version: 0, registers: base, registers_size: size as u32, dma_physical: 0, dma_size: 0, interrupt: false };
            let mut message = b"tpm".to_vec();
            message.extend_from_slice(&info.to_bytes());
            // Coherent: it does no DMA, so nothing is to be kept coherent.
            let device = Arc::new(Device::new(Bus::Fixed { start: base, size, interrupt: None }, true));
            // Never a platform device's too (platform-dev-1).
            crate::platform_devices::note_tpm(base, size);
            match ipc::kernel_send(to_init, &message, alloc::vec![(Object::Device(device), Rights::ALL)]) {
                Ok(()) => kprintln!("[tpm] a TPM 2.0 with {interface} at {base:#x} (locality 0, {size:#x} bytes): handed to init"),
                Err(error) => kprintln!("[tpm] could not hand it to init: {error:?}"),
            }
        }
        Err(why) => kprintln!("[tpm] TPM2 table: {why} - no TPM driver"),
    }
}
