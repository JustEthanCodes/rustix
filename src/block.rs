//! Bounded block-device request contracts.
//!
//! Device drivers implement the low-level operations; callers should use the
//! checked helpers so requests are range-checked before reaching them. The
//! writable contract does not itself provide a hardware driver or filesystem.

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
        self.validate_transfer(lba, output_len)
    }

    pub fn validate_write(self, lba: u64, input_len: usize) -> Result<(), BlockIoError> {
        self.validate_transfer(lba, input_len)
    }

    fn validate_transfer(self, lba: u64, transfer_len: usize) -> Result<(), BlockIoError> {
        if transfer_len == 0 {
            return Err(BlockIoError::ZeroLength);
        }
        if transfer_len > self.max_transfer_bytes as usize {
            return Err(BlockIoError::RequestTooLarge);
        }
        if !transfer_len.is_multiple_of(self.block_size as usize) {
            return Err(BlockIoError::UnalignedLength);
        }
        let blocks = (transfer_len / self.block_size as usize) as u64;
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
    WriteProtected,
    FlushUnsupported,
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

/// Optional bounded write capability. A successful write means the device
/// completed the request, but data may remain in a volatile device cache until
/// [`WritableBlockDevice::flush`] succeeds. The capability queries let a
/// filesystem reject a write-protected or non-flushable device before mounting
/// it writable; they must remain stable for the device's mounted lifetime.
pub trait WritableBlockDevice: BlockDevice {
    fn is_write_protected(&self) -> bool;

    fn supports_flush(&self) -> bool;
    /// Perform one already-validated write.
    ///
    /// # Safety
    /// The caller must ensure this request passes `geometry().validate_write`.
    /// Hardware drivers must also keep the input buffer valid for the complete
    /// device operation and quiesce DMA before returning or reusing device-owned
    /// memory after an error or timeout.
    unsafe fn write_blocks_unchecked(&mut self, lba: u64, input: &[u8])
        -> Result<(), BlockIoError>;

    /// Make all writes completed before this call durable on the medium. A
    /// successful return must not merely mean that data reached a volatile
    /// device cache. Devices without this capability should return
    /// [`BlockIoError::FlushUnsupported`].
    fn flush(&mut self) -> Result<(), BlockIoError>;
}

/// Validate geometry, range, alignment, and transfer bounds before dispatching
/// a write to a device that explicitly implements [`WritableBlockDevice`].
pub fn write_blocks_checked<D: WritableBlockDevice + ?Sized>(
    device: &mut D,
    lba: u64,
    input: &[u8],
) -> Result<(), BlockIoError> {
    device.geometry().validate_write(lba, input.len())?;
    if device.is_write_protected() {
        return Err(BlockIoError::WriteProtected);
    }
    // SAFETY: Geometry, range, and buffer length were validated above.
    unsafe { device.write_blocks_unchecked(lba, input) }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MemoryDisk {
        bytes: [u8; 1024],
        fail: Option<BlockIoError>,
        write_failure: Option<BlockIoError>,
        write_protected: bool,
        flush_supported: bool,
        flush_failure: Option<BlockIoError>,
        flush_count: usize,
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

    impl WritableBlockDevice for MemoryDisk {
        fn is_write_protected(&self) -> bool {
            self.write_protected
        }

        fn supports_flush(&self) -> bool {
            self.flush_supported
        }

        unsafe fn write_blocks_unchecked(
            &mut self,
            lba: u64,
            input: &[u8],
        ) -> Result<(), BlockIoError> {
            if let Some(error) = self.write_failure {
                return Err(error);
            }
            let start = lba as usize * 512;
            self.bytes[start..start + input.len()].copy_from_slice(input);
            Ok(())
        }

        fn flush(&mut self) -> Result<(), BlockIoError> {
            if !self.supports_flush() {
                return Err(BlockIoError::FlushUnsupported);
            }
            self.flush_count += 1;
            self.flush_failure.map_or(Ok(()), Err)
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
            write_failure: None,
            write_protected: false,
            flush_supported: true,
            flush_failure: None,
            flush_count: 0,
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

    #[test]
    fn checked_writes_validate_requests_and_propagate_failures() {
        let mut disk = MemoryDisk {
            bytes: [0; 1024],
            fail: None,
            write_failure: None,
            write_protected: false,
            flush_supported: true,
            flush_failure: None,
            flush_count: 0,
        };
        let data = [0x5a; 512];
        let original = disk.bytes;
        disk.write_protected = true;
        assert_eq!(
            write_blocks_checked(&mut disk, 1, &data),
            Err(BlockIoError::WriteProtected)
        );
        assert_eq!(disk.bytes, original);
        disk.write_protected = false;
        write_blocks_checked(&mut disk, 1, &data).unwrap();
        assert_eq!(&disk.bytes[512..], &data);

        let before = disk.bytes;
        assert_eq!(
            write_blocks_checked(&mut disk, 2, &data),
            Err(BlockIoError::OutOfRange)
        );
        assert_eq!(
            write_blocks_checked(&mut disk, 0, &[]),
            Err(BlockIoError::ZeroLength)
        );
        assert_eq!(
            write_blocks_checked(&mut disk, 0, &[0; 513]),
            Err(BlockIoError::UnalignedLength)
        );
        assert_eq!(disk.bytes, before);

        disk.write_failure = Some(BlockIoError::DeviceFailure);
        assert_eq!(
            write_blocks_checked(&mut disk, 0, &data),
            Err(BlockIoError::DeviceFailure)
        );
    }

    #[test]
    fn flush_reports_durability_or_unsupported_errors() {
        let mut disk = MemoryDisk {
            bytes: [0; 1024],
            fail: None,
            write_failure: None,
            write_protected: false,
            flush_supported: true,
            flush_failure: None,
            flush_count: 0,
        };
        assert!(disk.supports_flush());
        disk.flush().unwrap();
        assert_eq!(disk.flush_count, 1);
        disk.flush_supported = false;
        assert_eq!(disk.flush(), Err(BlockIoError::FlushUnsupported));
        assert_eq!(disk.flush_count, 1);
        disk.flush_supported = true;
        disk.flush_failure = Some(BlockIoError::FlushUnsupported);
        assert_eq!(disk.flush(), Err(BlockIoError::FlushUnsupported));
        assert_eq!(disk.flush_count, 2);
    }
}
