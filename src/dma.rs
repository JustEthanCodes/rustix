//! Fixed-size DMA frame ownership and identity-address policy.
//!
//! This records ownership and validates physical DMA masks for allocator-owned
//! frames. It does not configure an IOMMU, pin arbitrary memory, or isolate a
//! bus-mastering device. The platform must establish identity DMA addressing
//! and cache coherence before creating a policy.

use core::sync::atomic::{fence, Ordering};

use crate::frame::{Frame, FRAME_SIZE};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DmaError {
    InvalidAddressWidth,
    NonCoherentDevice,
    FrameOutOfRange,
    DeviceOwnsFrame,
    CpuOwnsFrame,
}

/// Platform facts required to expose allocator-owned RAM to a DMA device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IdentityDmaPolicy {
    address_bits: u8,
}

impl IdentityDmaPolicy {
    /// # Safety
    /// The caller must establish that DMA addresses are physical addresses
    /// (without required IOMMU translation), CPU/device access to normal RAM is
    /// coherent, and the driver limits the device to allocator-owned buffers.
    /// This does not isolate a bus-mastering device from other physical memory.
    pub unsafe fn new(address_bits: u8, coherent: bool) -> Result<Self, DmaError> {
        if !(1..=64).contains(&address_bits) {
            return Err(DmaError::InvalidAddressWidth);
        }
        if !coherent {
            return Err(DmaError::NonCoherentDevice);
        }
        Ok(Self { address_bits })
    }

    pub const fn address_bits(self) -> u8 {
        self.address_bits
    }
}

/// One allocator-owned frame with exclusive CPU/device ownership transitions.
#[derive(Debug)]
pub struct DmaBuffer {
    frame: Frame,
    dma_address: u64,
    device_owned: bool,
}

impl DmaBuffer {
    pub fn new(frame: Frame, policy: IdentityDmaPolicy) -> Result<Self, DmaBufferCreateError> {
        let address = frame.address();
        let last_byte = address.checked_add(FRAME_SIZE - 1);
        let address_fits = last_byte
            .is_some_and(|last| policy.address_bits == 64 || last < (1u64 << policy.address_bits));
        if address & (FRAME_SIZE - 1) != 0 || !address_fits {
            return Err(DmaBufferCreateError {
                error: DmaError::FrameOutOfRange,
                frame,
            });
        }
        Ok(Self {
            frame,
            dma_address: address,
            device_owned: false,
        })
    }

    pub const fn dma_address(&self) -> u64 {
        self.dma_address
    }

    pub const fn cpu_owns_frame(&self) -> bool {
        !self.device_owned
    }

    pub fn frame(&self) -> Result<&Frame, DmaError> {
        if self.device_owned {
            Err(DmaError::DeviceOwnsFrame)
        } else {
            Ok(&self.frame)
        }
    }

    /// Publish CPU writes and transfer exclusive access to the device driver.
    pub fn handoff_to_device(&mut self) -> Result<DmaLease<'_>, DmaError> {
        if self.device_owned {
            return Err(DmaError::DeviceOwnsFrame);
        }
        fence(Ordering::Release);
        self.device_owned = true;
        Ok(DmaLease { buffer: self })
    }

    /// Reclaim a handed-off frame after the driver has quiesced the device.
    ///
    /// # Safety
    /// The device must no longer be able to access this frame. A timeout alone
    /// is not proof; the caller must observe completion or a reset/stop guarantee.
    pub unsafe fn reclaim_after_device_quiesced(&mut self) -> Result<(), DmaError> {
        if !self.device_owned {
            return Err(DmaError::CpuOwnsFrame);
        }
        fence(Ordering::Acquire);
        self.device_owned = false;
        Ok(())
    }

    /// Return the token only if CPU ownership has been restored.
    pub fn into_frame(self) -> Result<Frame, Self> {
        if self.device_owned {
            Err(self)
        } else {
            Ok(self.frame)
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct DmaBufferCreateError {
    pub error: DmaError,
    pub frame: Frame,
}

/// Exclusive authority to expose a DMA frame to one device request.
pub struct DmaLease<'a> {
    buffer: &'a mut DmaBuffer,
}

impl DmaLease<'_> {
    pub const fn dma_address(&self) -> u64 {
        self.buffer.dma_address
    }

    pub const fn length(&self) -> usize {
        FRAME_SIZE as usize
    }

    /// Restore CPU ownership after the device can no longer access this frame.
    ///
    /// # Safety
    /// The device must be quiescent for this frame: completion must be observed,
    /// or reset/stop must guarantee that no later DMA can occur. A timeout alone
    /// is not proof of quiescence.
    pub unsafe fn complete_after_device_quiesced(self) {
        // SAFETY: The caller's safety contract is exactly the required
        // quiescence guarantee for this frame.
        unsafe { self.buffer.reclaim_after_device_quiesced() }
            .expect("DMA lease retains device ownership until completion");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::FrameAllocator;
    use crate::memory::{MemoryMap, RawMemoryRegion};

    fn allocator_at(base: u64) -> FrameAllocator {
        let map = MemoryMap::from_raw(&[RawMemoryRegion {
            base,
            length: FRAME_SIZE * 2,
            kind: 0,
        }])
        .unwrap();
        FrameAllocator::from_memory_map(&map).unwrap()
    }

    fn policy(bits: u8) -> IdentityDmaPolicy {
        // SAFETY: Unit tests validate arithmetic only and model a coherent,
        // identity-addressed device domain.
        unsafe { IdentityDmaPolicy::new(bits, true).unwrap() }
    }

    #[test]
    fn validates_dma_mask_and_returns_frame_on_failure() {
        let mut allocator = allocator_at(0x10_0000);
        let frame = allocator.allocate().unwrap();
        let buffer = DmaBuffer::new(frame, policy(20)).unwrap_err();
        assert_eq!(buffer.error, DmaError::FrameOutOfRange);
        assert_eq!(buffer.frame.address(), 0x10_0000);
        allocator.deallocate(buffer.frame).unwrap();
        assert_eq!(allocator.free_frames(), 2);
    }

    #[test]
    fn device_handoff_blocks_cpu_access_until_explicit_quiescence() {
        let mut allocator = allocator_at(0x10_0000);
        let frame = allocator.allocate().unwrap();
        let mut buffer = DmaBuffer::new(frame, policy(32)).unwrap();
        assert_eq!(buffer.dma_address(), 0x10_0000);
        assert_eq!(buffer.frame().unwrap().address(), 0x10_0000);
        {
            let lease = buffer.handoff_to_device().unwrap();
            assert_eq!(lease.dma_address(), 0x10_0000);
            assert_eq!(lease.length(), FRAME_SIZE as usize);
            // SAFETY: This test models a completed device request.
            unsafe { lease.complete_after_device_quiesced() };
        }
        assert!(buffer.cpu_owns_frame());
        let frame = buffer.into_frame().unwrap();
        allocator.deallocate(frame).unwrap();
        assert_eq!(allocator.free_frames(), 2);
    }

    #[test]
    fn incomplete_lease_requires_explicit_quiescence_before_reclamation() {
        let mut allocator = allocator_at(0x10_0000);
        let frame = allocator.allocate().unwrap();
        let mut buffer = DmaBuffer::new(frame, policy(32)).unwrap();
        // Abandon the lease immediately: the frame must stay device-owned.
        buffer.handoff_to_device().unwrap();
        assert_eq!(buffer.frame(), Err(DmaError::DeviceOwnsFrame));
        let mut buffer = match buffer.into_frame() {
            Ok(_) => panic!("device-owned frame was reclaimed"),
            Err(buffer) => buffer,
        };
        assert_eq!(allocator.free_frames(), 1);
        // SAFETY: Model reset-confirmed quiescence after an incomplete request.
        unsafe { buffer.reclaim_after_device_quiesced() }.unwrap();
        let frame = buffer.into_frame().unwrap();
        allocator.deallocate(frame).unwrap();
        assert_eq!(allocator.free_frames(), 2);
    }

    #[test]
    fn rejects_invalid_dma_policy() {
        // SAFETY: No device is involved; these calls test constructor validation.
        assert_eq!(
            unsafe { IdentityDmaPolicy::new(0, true) },
            Err(DmaError::InvalidAddressWidth)
        );
        assert_eq!(
            unsafe { IdentityDmaPolicy::new(65, true) },
            Err(DmaError::InvalidAddressWidth)
        );
        assert_eq!(
            unsafe { IdentityDmaPolicy::new(32, false) },
            Err(DmaError::NonCoherentDevice)
        );
    }
}
