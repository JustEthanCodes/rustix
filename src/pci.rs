//! Bounded PCI configuration discovery records and header decoding.
//!
//! This module performs no I/O or physical mapping. The platform layer supplies
//! validated ECAM reads and retains only a fixed-capacity inventory.

use crate::acpi::Mcfg;

pub const MAX_PCI_DEVICES: usize = 128;
pub const MAX_PCI_BUS_SCANS: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PciAddress {
    pub segment_group: u16,
    pub bus: u8,
    pub device: u8,
    pub function: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PciDevice {
    pub address: PciAddress,
    pub vendor_id: u16,
    pub device_id: u16,
    pub programming_interface: u8,
    pub subclass: u8,
    pub class_code: u8,
    pub header_type: u8,
}

impl PciDevice {
    /// Decode the first 16 bytes of a PCI function header. `None` means absent.
    pub fn from_config_header(address: PciAddress, bytes: &[u8; 16]) -> Option<Self> {
        let vendor_id = u16::from_le_bytes([bytes[0], bytes[1]]);
        if vendor_id == u16::MAX {
            return None;
        }
        Some(Self {
            address,
            vendor_id,
            device_id: u16::from_le_bytes([bytes[2], bytes[3]]),
            programming_interface: bytes[9],
            subclass: bytes[10],
            class_code: bytes[11],
            header_type: bytes[14],
        })
    }

    pub const fn is_multifunction(self) -> bool {
        self.header_type & 0x80 != 0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PciInventoryError {
    CapacityExceeded,
}

/// Fixed-capacity PCI function inventory. No BARs are probed or assigned here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PciInventory {
    devices: [Option<PciDevice>; MAX_PCI_DEVICES],
    device_count: usize,
}

impl PciInventory {
    pub const fn new() -> Self {
        Self {
            devices: [None; MAX_PCI_DEVICES],
            device_count: 0,
        }
    }

    pub const fn device_count(&self) -> usize {
        self.device_count
    }

    pub fn device_at(&self, index: usize) -> Option<PciDevice> {
        self.devices.get(index).copied().flatten()
    }

    pub fn devices(&self) -> impl Iterator<Item = &PciDevice> {
        self.devices[..self.device_count].iter().flatten()
    }

    pub fn record_config_header(
        &mut self,
        address: PciAddress,
        bytes: &[u8; 16],
    ) -> Result<Option<PciDevice>, PciInventoryError> {
        let Some(device) = PciDevice::from_config_header(address, bytes) else {
            return Ok(None);
        };
        if self.device_count == MAX_PCI_DEVICES {
            return Err(PciInventoryError::CapacityExceeded);
        }
        self.devices[self.device_count] = Some(device);
        self.device_count += 1;
        Ok(Some(device))
    }
}

impl Default for PciInventory {
    fn default() -> Self {
        Self::new()
    }
}

/// Return the bounded number of bus numbers represented by an MCFG.
///
/// The platform enumeration loop is deliberately capped across all segments;
/// a larger table is rejected rather than silently producing a partial scan.
pub fn bounded_bus_count(mcfg: &Mcfg) -> Option<usize> {
    let mut count = 0usize;
    for index in 0..mcfg.allocation_count() {
        let allocation = mcfg.allocation_at(index)?;
        let allocation_buses = usize::from(allocation.end_bus - allocation.start_bus) + 1;
        count = count.checked_add(allocation_buses)?;
        if count > MAX_PCI_BUS_SCANS {
            return None;
        }
    }
    Some(count)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acpi::{Mcfg, Sdt};
    extern crate std;

    fn empty_mcfg() -> Mcfg {
        let mut bytes = [0u8; 44];
        bytes[..4].copy_from_slice(b"MCFG");
        let length = bytes.len() as u32;
        bytes[4..8].copy_from_slice(&length.to_le_bytes());
        bytes[9] = 0u8.wrapping_sub(bytes.iter().fold(0u8, |sum, byte| sum.wrapping_add(*byte)));
        Mcfg::parse(Sdt::parse(&bytes).unwrap()).unwrap()
    }

    fn mcfg_with_bus_ranges(ranges: &[(u64, u16, u8, u8)]) -> Mcfg {
        let mut bytes = std::vec![0u8; 44 + ranges.len() * 16];
        bytes[..4].copy_from_slice(b"MCFG");
        let length = bytes.len() as u32;
        bytes[4..8].copy_from_slice(&length.to_le_bytes());
        for (index, (base, segment, start, end)) in ranges.iter().copied().enumerate() {
            let offset = 44 + index * 16;
            bytes[offset..offset + 8].copy_from_slice(&base.to_le_bytes());
            bytes[offset + 8..offset + 10].copy_from_slice(&segment.to_le_bytes());
            bytes[offset + 10] = start;
            bytes[offset + 11] = end;
        }
        bytes[9] = 0u8.wrapping_sub(bytes.iter().fold(0u8, |sum, byte| sum.wrapping_add(*byte)));
        Mcfg::parse(Sdt::parse(&bytes).unwrap()).unwrap()
    }

    fn function_header(vendor_id: u16, device_id: u16, header_type: u8) -> [u8; 16] {
        let mut bytes = [0u8; 16];
        bytes[0..2].copy_from_slice(&vendor_id.to_le_bytes());
        bytes[2..4].copy_from_slice(&device_id.to_le_bytes());
        bytes[9] = 0x12;
        bytes[10] = 0x34;
        bytes[11] = 0x56;
        bytes[14] = header_type;
        bytes
    }

    #[test]
    fn decodes_present_and_absent_function_headers() {
        let address = PciAddress {
            segment_group: 2,
            bus: 7,
            device: 31,
            function: 4,
        };
        let bytes = function_header(0x1234, 0xabcd, 0x80);
        assert_eq!(
            PciDevice::from_config_header(address, &bytes),
            Some(PciDevice {
                address,
                vendor_id: 0x1234,
                device_id: 0xabcd,
                programming_interface: 0x12,
                subclass: 0x34,
                class_code: 0x56,
                header_type: 0x80,
            })
        );
        assert!(PciDevice::from_config_header(address, &bytes)
            .unwrap()
            .is_multifunction());
        assert!(PciDevice::from_config_header(address, &function_header(u16::MAX, 0, 0)).is_none());
    }

    #[test]
    fn inventory_is_bounded_and_does_not_store_absent_functions() {
        let mut inventory = PciInventory::new();
        let header = function_header(0x8086, 0x1234, 0);
        for device in 0..MAX_PCI_DEVICES {
            let address = PciAddress {
                segment_group: 0,
                bus: 0,
                device: (device % 32) as u8,
                function: (device / 32) as u8,
            };
            assert!(inventory
                .record_config_header(address, &header)
                .unwrap()
                .is_some());
        }
        assert_eq!(inventory.device_count(), MAX_PCI_DEVICES);
        assert_eq!(
            inventory.record_config_header(
                PciAddress {
                    segment_group: 0,
                    bus: 1,
                    device: 0,
                    function: 0,
                },
                &header,
            ),
            Err(PciInventoryError::CapacityExceeded)
        );
        assert_eq!(
            inventory.record_config_header(
                PciAddress {
                    segment_group: 0,
                    bus: 1,
                    device: 0,
                    function: 0,
                },
                &function_header(u16::MAX, 0, 0),
            ),
            Ok(None)
        );
    }

    #[test]
    fn rejects_bus_inventory_above_fixed_scan_bound() {
        assert_eq!(bounded_bus_count(&empty_mcfg()), Some(0));
        let one_segment = mcfg_with_bus_ranges(&[(0x8000_0000, 0, 0, u8::MAX)]);
        assert_eq!(bounded_bus_count(&one_segment), Some(MAX_PCI_BUS_SCANS));
        let two_segments =
            mcfg_with_bus_ranges(&[(0x8000_0000, 0, 0, u8::MAX), (0x9000_0000, 1, 0, u8::MAX)]);
        assert_eq!(bounded_bus_count(&two_segments), None);
    }
}
