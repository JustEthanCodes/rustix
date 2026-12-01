//! Bounded read-only block-device request contract.
//!
//! Device drivers implement the low-level operation; callers should use
//! [`read_blocks_checked`] so requests are range-checked before reaching them.
//! This is not an on-disk filesystem or a hardware driver.

/// Maximum byte count accepted by one read request.
pub const MAX_BLOCK_TRANSFER_BYTES: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlockGeometry {
    block_size: u32,
    block_count: u64,
    max_transfer_bytes: u32,
}

impl BlockGeometry {
    pub fn new(
        block_size: u32,
        block_count: u64,
        max_transfer_bytes: u32,
    ) -> Result<Self, BlockIoError> {
        if !(512..=4096).contains(&block_size)
            || !block_size.is_power_of_two()
            || block_count == 0
            || max_transfer_bytes < block_size
            || max_transfer_bytes as usize > MAX_BLOCK_TRANSFER_BYTES
            || !max_transfer_bytes.is_multiple_of(block_size)
        {
            return Err(BlockIoError::InvalidGeometry);
        }
        Ok(Self {
            block_size,
            block_count,
            max_transfer_bytes,
        })
    }

    pub const fn block_size(self) -> u32 {
        self.block_size
    }

    pub const fn block_count(self) -> u64 {
        self.block_count
    }

    pub const fn max_transfer_bytes(self) -> u32 {
        self.max_transfer_bytes
    }

    pub fn validate_read(self, lba: u64, output_len: usize) -> Result<(), BlockIoError> {
        if output_len == 0 {
            return Err(BlockIoError::ZeroLength);
        }
        if output_len > self.max_transfer_bytes as usize {
            return Err(BlockIoError::RequestTooLarge);
        }
        if !output_len.is_multiple_of(self.block_size as usize) {
            return Err(BlockIoError::UnalignedLength);
        }
        let blocks = (output_len / self.block_size as usize) as u64;
        let end_lba = lba.checked_add(blocks).ok_or(BlockIoError::OutOfRange)?;
        if end_lba > self.block_count {
            return Err(BlockIoError::OutOfRange);
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockIoError {
    InvalidGeometry,
    ZeroLength,
    UnalignedLength,
    RequestTooLarge,
    OutOfRange,
    TimedOut,
    DeviceFailure,
}

/// Minimal read-only block backend contract. Drivers must report timeout and
/// device errors, and must not return success until the caller's output is safe
/// to read. Requests should enter through [`read_blocks_checked`].
pub trait BlockDevice {
    fn geometry(&self) -> BlockGeometry;

    /// Perform one already-validated read.
    ///
    /// # Safety
    /// The caller must ensure this request passes `geometry().validate_read`.
    /// Hardware drivers must also ensure their buffers remain valid for the
    /// complete device operation and that timeout handling quiesces DMA before
    /// returning/reusing device-owned memory.
    unsafe fn read_blocks_unchecked(
        &mut self,
        lba: u64,
        output: &mut [u8],
    ) -> Result<(), BlockIoError>;
}

/// Validate geometry, range, alignment, and transfer bounds before dispatch.
pub fn read_blocks_checked<D: BlockDevice + ?Sized>(
    device: &mut D,
    lba: u64,
    output: &mut [u8],
) -> Result<(), BlockIoError> {
    device.geometry().validate_read(lba, output.len())?;
    // SAFETY: Geometry, range, and buffer length were validated above.
    unsafe { device.read_blocks_unchecked(lba, output) }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MemoryDisk {
        bytes: [u8; 1024],
        fail: Option<BlockIoError>,
    }

    impl BlockDevice for MemoryDisk {
        fn geometry(&self) -> BlockGeometry {
            BlockGeometry::new(512, 2, 1024).unwrap()
        }

        unsafe fn read_blocks_unchecked(
            &mut self,
            lba: u64,
            output: &mut [u8],
        ) -> Result<(), BlockIoError> {
            if let Some(error) = self.fail {
                return Err(error);
            }
            let start = lba as usize * 512;
            output.copy_from_slice(&self.bytes[start..start + output.len()]);
            Ok(())
        }
    }

    #[test]
    fn geometry_and_read_requests_are_bounded() {
        assert_eq!(
            BlockGeometry::new(0, 1, 512),
            Err(BlockIoError::InvalidGeometry)
        );
        assert_eq!(
            BlockGeometry::new(513, 1, 513),
            Err(BlockIoError::InvalidGeometry)
        );
        assert_eq!(
            BlockGeometry::new(512, 0, 512),
            Err(BlockIoError::InvalidGeometry)
        );
        assert_eq!(
            BlockGeometry::new(512, 1, 513),
            Err(BlockIoError::InvalidGeometry)
        );
        let geometry = BlockGeometry::new(512, 4, 1024).unwrap();
        assert_eq!(geometry.validate_read(0, 0), Err(BlockIoError::ZeroLength));
        assert_eq!(
            geometry.validate_read(0, 513),
            Err(BlockIoError::UnalignedLength)
        );
        assert_eq!(
            geometry.validate_read(0, 1536),
            Err(BlockIoError::RequestTooLarge)
        );
        assert_eq!(
            geometry.validate_read(3, 1024),
            Err(BlockIoError::OutOfRange)
        );
        assert_eq!(
            geometry.validate_read(u64::MAX, 512),
            Err(BlockIoError::OutOfRange)
        );
        assert_eq!(geometry.validate_read(2, 1024), Ok(()));
    }

    #[test]
    fn checked_read_dispatches_and_propagates_device_errors() {
        let mut disk = MemoryDisk {
            bytes: [0; 1024],
            fail: None,
        };
        disk.bytes[512..].fill(0x5a);
        let mut output = [0; 512];
        read_blocks_checked(&mut disk, 1, &mut output).unwrap();
        assert!(output.iter().all(|byte| *byte == 0x5a));
        assert_eq!(
            read_blocks_checked(&mut disk, 2, &mut output),
            Err(BlockIoError::OutOfRange)
        );
        disk.fail = Some(BlockIoError::TimedOut);
        assert_eq!(
            read_blocks_checked(&mut disk, 0, &mut output),
            Err(BlockIoError::TimedOut)
        );
    }
}
