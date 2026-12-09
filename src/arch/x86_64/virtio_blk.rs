//! QEMU-only legacy virtio-blk polling path used by the storage smokes.
//!
//! This driver accepts only the transitional virtio-blk PCI function in segment
//! zero with a firmware-assigned I/O BAR. It relies on the caller's documented
//! QEMU identity-DMA/coherent-RAM setup; it does not authorize arbitrary PCI DMA,
//! provide an IOMMU, or support non-coherent hardware.

use core::hint::spin_loop;
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{fence, Ordering};

use crate::arch::x86_64::io;
use rustix_kernel::block::{BlockDevice, BlockGeometry, BlockIoError, WritableBlockDevice};
use rustix_kernel::dma::{DmaBuffer, IdentityDmaPolicy};
use rustix_kernel::frame::{Frame, FrameAllocator, FRAME_SIZE};
use rustix_kernel::memory::MemoryMap;
use rustix_kernel::pci::{PciAddress, PciDevice};

const VIRTIO_VENDOR_ID: u16 = 0x1af4;
const VIRTIO_BLK_TRANSITIONAL_ID: u16 = 0x1001;
const PCI_CONFIG_ADDRESS: u16 = 0x0cf8;
const PCI_CONFIG_DATA: u16 = 0x0cfc;
const PCI_COMMAND_IO: u16 = 1;
const PCI_COMMAND_BUS_MASTER: u16 = 1 << 2;
const PCI_COMMAND_INTX_DISABLE: u16 = 1 << 10;
const VIRTIO_QUEUE_MAX: u16 = 8;
const QUEUE_BYTES: usize = 2 * FRAME_SIZE as usize;
const DESCRIPTORS_OFFSET: usize = 0;

const USED_OFFSET: usize = FRAME_SIZE as usize;
const REQUEST_DATA_OFFSET: usize = 64;
const REQUEST_STATUS_OFFSET: usize = REQUEST_DATA_OFFSET + 512;
const VIRTIO_BLK_F_RO: u32 = 1 << 5;
const VIRTIO_BLK_F_FLUSH: u32 = 1 << 9;
const VIRTIO_BLK_T_IN: u32 = 0;
const VIRTIO_BLK_T_OUT: u32 = 1;
const VIRTIO_BLK_T_FLUSH: u32 = 4;
const POLL_LIMIT: usize = 10_000_000;
const RESET_POLL_LIMIT: usize = 100_000;

#[repr(C)]
#[derive(Clone, Copy)]
struct Descriptor {
    address: u64,
    length: u32,
    flags: u16,
    next: u16,
}

const _: () = assert!(core::mem::size_of::<Descriptor>() == 16);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VirtioBlkError {
    UnsupportedFunction,
    UnsupportedPciAddress,
    InvalidBar,
    InvalidDmaAddress,
    FrameExhausted,
    InvalidQueueSize,
    InvalidCapacity,
    DeviceDidNotReset,
    DeviceDidNotStart,
    FrameReleaseFailed,
}

/// A single-queue, one-sector, polled legacy virtio-blk device.
///
/// Queue memory is shared according to the split-virtqueue protocol and remains
/// allocated until reset. The request frame has exclusive CPU/device ownership
/// through `DmaBuffer`. Dropping without `shutdown` intentionally leaks frame
/// tokens (and retries reset) rather than making potentially active DMA memory
/// allocatable again.
pub struct VirtioBlkDevice {
    address: PciAddress,
    io_base: u16,
    saved_command: u16,
    geometry: BlockGeometry,
    queue_size: u16,
    available_offset: usize,
    queue_frames: [Option<Frame>; 2],
    queue_virtual: *mut u8,
    request: Option<DmaBuffer>,
    request_virtual: *mut u8,
    last_used_index: u16,
    started: bool,
    stopped: bool,
    write_protected: bool,
    flush_supported: bool,
    #[cfg(feature = "probe-storage")]
    test_request_type: Option<u32>,
    #[cfg(feature = "probe-storage")]
    suppress_next_notify: bool,
}

impl VirtioBlkDevice {
    /// Initialize a firmware-assigned QEMU transitional virtio-blk function.
    ///
    /// # Safety
    /// The caller must establish a QEMU q35 environment with `disable-modern=on`,
    /// a coherent identity-DMA domain, and no unmediated competing driver. The
    /// PCI function must be the selected storage device and its I/O BAR must be
    /// assigned by firmware. This path is not a general PCI authorization policy.
    pub unsafe fn initialize(
        device: PciDevice,
        memory_map: &MemoryMap,
        hhdm_offset: u64,
        physical_address_bits: u8,
        virtual_address_bits: u8,
        allocator: &mut FrameAllocator,
    ) -> Result<Self, VirtioBlkError> {
        if device.address.segment_group != 0
            || device.address.device >= 32
            || device.address.function >= 8
        {
            return Err(VirtioBlkError::UnsupportedPciAddress);
        }
        if device.vendor_id != VIRTIO_VENDOR_ID
            || device.device_id != VIRTIO_BLK_TRANSITIONAL_ID
            || device.class_code != 0x01
            || device.subclass != 0x00
            || device.header_type & 0x7f != 0
        {
            return Err(VirtioBlkError::UnsupportedFunction);
        }

        // Defence in depth: never trust the caller's cached identity alone.
        // Re-read this function's config header from hardware and require it
        // to match before touching BAR0 or enabling bus mastering, so a
        // stale/synthetic `PciDevice` cannot aim DMA at the wrong function.
        let mut header = [0u8; 16];
        for (index, chunk) in header.chunks_mut(4).enumerate() {
            // SAFETY: Segment/device/function bounds were validated above and
            // the offsets are the aligned first 16 config bytes.
            let value = unsafe { pci_read_u32(device.address, (index * 4) as u8)? };
            chunk.copy_from_slice(&value.to_le_bytes());
        }
        let Some(current) = PciDevice::from_config_header(device.address, &header) else {
            return Err(VirtioBlkError::UnsupportedFunction);
        };
        if current.vendor_id != device.vendor_id
            || current.device_id != device.device_id
            || current.programming_interface != device.programming_interface
            || current.subclass != device.subclass
            || current.class_code != device.class_code
            || current.header_type & 0x7f != device.header_type & 0x7f
        {
            return Err(VirtioBlkError::UnsupportedFunction);
        }

        // SAFETY: The only caller is the opt-in QEMU smoke, which configures a
        // coherent identity-addressed virtio device and retains these frames.
        let dma_policy = unsafe { IdentityDmaPolicy::new(32, true) }
            .map_err(|_| VirtioBlkError::InvalidDmaAddress)?;
        let bar0 = unsafe { pci_read_u32(device.address, 0x10)? };
        if bar0 & 1 == 0 {
            return Err(VirtioBlkError::InvalidBar);
        }
        let base = bar0 & !0x3;
        if base == 0 || base & 0xffff_0000 != 0 || base + 0x20 > 0x1_0000 {
            return Err(VirtioBlkError::InvalidBar);
        }
        let base = base as u16;
        let saved_command = unsafe { pci_read_u16(device.address, 0x04)? };

        let queue_run = allocator
            .allocate_contiguous::<2>()
            .ok_or(VirtioBlkError::FrameExhausted)?;
        let [Some(queue0), Some(queue1)] = queue_run.into_frames() else {
            // The allocator's fixed-count run guarantees both slots are present.
            return Err(VirtioBlkError::FrameExhausted);
        };
        let Some(request_frame) = allocator.allocate() else {
            release_frame(allocator, queue0);
            release_frame(allocator, queue1);
            return Err(VirtioBlkError::FrameExhausted);
        };

        if !address_fits_32_bits(queue0.address())
            || !address_fits_32_bits(queue1.address())
            || !address_fits_32_bits(request_frame.address())
            || queue1.address() != queue0.address() + FRAME_SIZE
        {
            release_frame(allocator, queue0);
            release_frame(allocator, queue1);
            release_frame(allocator, request_frame);
            return Err(VirtioBlkError::InvalidDmaAddress);
        }

        let queue_virtual = match queue0.hhdm_address(
            memory_map,
            hhdm_offset,
            Some(physical_address_bits),
            virtual_address_bits,
        ) {
            Ok(address) => address as *mut u8,
            Err(_) => {
                release_frame(allocator, queue0);
                release_frame(allocator, queue1);
                release_frame(allocator, request_frame);
                return Err(VirtioBlkError::InvalidDmaAddress);
            }
        };
        let request = match DmaBuffer::new(request_frame, dma_policy) {
            Ok(request) => request,
            Err(error) => {
                release_frame(allocator, queue0);
                release_frame(allocator, queue1);
                release_frame(allocator, error.frame);
                return Err(VirtioBlkError::InvalidDmaAddress);
            }
        };
        let request_virtual = match request.frame().and_then(|frame| {
            frame
                .hhdm_address(
                    memory_map,
                    hhdm_offset,
                    Some(physical_address_bits),
                    virtual_address_bits,
                )
                .map_err(|_| rustix_kernel::dma::DmaError::FrameOutOfRange)
        }) {
            Ok(address) => address as *mut u8,
            Err(_) => {
                release_frame(allocator, queue0);
                release_frame(allocator, queue1);
                if let Ok(frame) = request.into_frame() {
                    release_frame(allocator, frame);
                }
                return Err(VirtioBlkError::InvalidDmaAddress);
            }
        };

        let mut driver = Self {
            address: device.address,
            io_base: base,
            saved_command,
            geometry: BlockGeometry::new(512, 1, 512).expect("constant geometry is valid"),
            queue_size: 0,
            available_offset: 0,
            queue_frames: [Some(queue0), Some(queue1)],
            queue_virtual,
            request: Some(request),
            request_virtual,
            last_used_index: 0,
            started: false,
            stopped: false,
            write_protected: false,
            flush_supported: false,
            #[cfg(feature = "probe-storage")]
            test_request_type: None,
            #[cfg(feature = "probe-storage")]
            suppress_next_notify: false,
        };

        let start_result = unsafe { driver.start() };
        if let Err(error) = start_result {
            if driver.stop_device() {
                let _ = driver.release_frames(allocator);
            }
            return Err(error);
        }
        Ok(driver)
    }

    pub const fn pci_address(&self) -> PciAddress {
        self.address
    }

    #[cfg(feature = "probe-storage")]
    pub fn probe_unsupported_request_next(&mut self) {
        self.test_request_type = Some(u32::MAX);
    }

    #[cfg(feature = "probe-storage")]
    pub fn probe_timeout_next(&mut self) {
        self.suppress_next_notify = true;
    }

    /// Reset/stop the device before returning any DMA frame tokens.
    pub fn shutdown(mut self, allocator: &mut FrameAllocator) -> Result<(), VirtioBlkError> {
        if !self.stop_device() {
            return Err(VirtioBlkError::DeviceDidNotReset);
        }
        self.release_frames(allocator)
    }

    unsafe fn start(&mut self) -> Result<(), VirtioBlkError> {
        // Enable I/O decoding only, with legacy INTx disabled: this polled
        // driver never registers an interrupt route. Bus mastering remains
        // disabled until the checked queue addresses have been programmed.
        unsafe {
            pci_write_u16(
                self.address,
                0x04,
                (self.saved_command | PCI_COMMAND_IO | PCI_COMMAND_INTX_DISABLE)
                    & !PCI_COMMAND_BUS_MASTER,
            )?;
        }
        if !reset_device_registers(self.address, self.io_base, self.saved_command, true) {
            return Err(VirtioBlkError::DeviceDidNotReset);
        }
        self.stopped = false;
        unsafe { io::write_u8(self.io_base + 0x12, 1) };
        unsafe { io::write_u8(self.io_base + 0x12, 3) };

        // Accept only the read-only and flush features understood by this
        // driver. Flush is required by persistent filesystems before they can
        // claim a completed update is durable.
        let device_features = unsafe { io::read_u32(self.io_base) };
        self.write_protected = device_features & VIRTIO_BLK_F_RO != 0;
        self.flush_supported = device_features & VIRTIO_BLK_F_FLUSH != 0;
        let accepted_features = device_features & (VIRTIO_BLK_F_RO | VIRTIO_BLK_F_FLUSH);
        unsafe { io::write_u32(self.io_base + 0x04, accepted_features) };
        unsafe { io::write_u16(self.io_base + 0x0e, 0) };
        let queue_size = unsafe { io::read_u16(self.io_base + 0x0c) };
        if !(3..=VIRTIO_QUEUE_MAX).contains(&queue_size) {
            return Err(VirtioBlkError::InvalidQueueSize);
        }
        self.queue_size = queue_size;
        self.available_offset = DESCRIPTORS_OFFSET + 16 * usize::from(queue_size);

        let queue0 = self.queue_frames[0]
            .as_ref()
            .expect("queue frame remains owned")
            .address();
        // SAFETY: Both frames are allocator-owned, HHDM-validated, contiguous,
        // and exclusively retained by this driver for the queue lifetime.
        unsafe { core::ptr::write_bytes(self.queue_virtual, 0, QUEUE_BYTES) };
        unsafe { io::write_u32(self.io_base + 0x08, (queue0 >> 12) as u32) };

        let capacity_low = unsafe { io::read_u32(self.io_base + 0x14) };
        let capacity_high = unsafe { io::read_u32(self.io_base + 0x18) };
        let capacity = (u64::from(capacity_high) << 32) | u64::from(capacity_low);
        if capacity == 0 {
            return Err(VirtioBlkError::InvalidCapacity);
        }
        self.geometry =
            BlockGeometry::new(512, capacity, 512).map_err(|_| VirtioBlkError::InvalidCapacity)?;

        let command = unsafe { pci_read_u16(self.address, 0x04)? };
        unsafe {
            pci_write_u16(
                self.address,
                0x04,
                command | PCI_COMMAND_IO | PCI_COMMAND_BUS_MASTER | PCI_COMMAND_INTX_DISABLE,
            )?;
        }
        let enabled_command = unsafe { pci_read_u16(self.address, 0x04)? };
        if enabled_command & (PCI_COMMAND_IO | PCI_COMMAND_BUS_MASTER)
            != PCI_COMMAND_IO | PCI_COMMAND_BUS_MASTER
        {
            return Err(VirtioBlkError::DeviceDidNotStart);
        }
        unsafe { io::write_u8(self.io_base + 0x12, 7) };
        let status = unsafe { io::read_u8(self.io_base + 0x12) };
        if status != 7 {
            return Err(VirtioBlkError::DeviceDidNotStart);
        }
        self.started = true;
        Ok(())
    }

    fn stop_device(&mut self) -> bool {
        if self.stopped {
            return true;
        }
        if reset_device_registers(self.address, self.io_base, self.saved_command, false) {
            self.started = false;
            self.stopped = true;
            true
        } else {
            self.started = false;
            false
        }
    }

    fn release_frames(&mut self, allocator: &mut FrameAllocator) -> Result<(), VirtioBlkError> {
        if let Some(request) = self.request.take() {
            let frame = request
                .into_frame()
                .map_err(|_| VirtioBlkError::FrameReleaseFailed)?;
            allocator
                .deallocate(frame)
                .map_err(|_| VirtioBlkError::FrameReleaseFailed)?;
        }
        for frame in &mut self.queue_frames {
            if let Some(frame) = frame.take() {
                allocator
                    .deallocate(frame)
                    .map_err(|_| VirtioBlkError::FrameReleaseFailed)?;
            }
        }
        Ok(())
    }
}

impl VirtioBlkDevice {
    /// Submit one request through the retained single queue. `&mut self`
    /// serializes requests; initialization owns and validates the queue/request
    /// mappings for the device lifetime.
    fn submit_request(
        &mut self,
        request_type: u32,
        lba: u64,
        data_len: usize,
        device_writes_data: bool,
    ) -> Result<(), BlockIoError> {
        if !self.started || self.stopped {
            return Err(BlockIoError::DeviceFailure);
        }
        if lba >= self.geometry.block_count() || (data_len != 0 && data_len != 512) {
            return Err(BlockIoError::OutOfRange);
        }
        let request = self.request.as_mut().ok_or(BlockIoError::DeviceFailure)?;
        let request_frame = request.frame().map_err(|_| BlockIoError::DeviceFailure)?;
        let request_address = request_frame.address();
        #[cfg(feature = "probe-storage")]
        let request_type = self.test_request_type.take().unwrap_or(request_type);
        unsafe {
            write_volatile(self.request_virtual.cast::<u32>(), request_type);
            write_volatile(self.request_virtual.add(4).cast::<u32>(), 0);
            write_volatile(self.request_virtual.add(8).cast::<u64>(), lba);
            self.request_virtual
                .add(REQUEST_STATUS_OFFSET)
                .write_volatile(0xff);
        }

        let queue = self.queue_virtual;
        let descriptor_table = unsafe { queue.add(DESCRIPTORS_OFFSET).cast::<Descriptor>() };
        let status_index = if data_len == 0 { 1 } else { 2 };
        unsafe {
            write_volatile(
                descriptor_table,
                Descriptor {
                    address: request_address,
                    length: 16,
                    flags: 1,
                    next: 1,
                },
            );
            if data_len != 0 {
                write_volatile(
                    descriptor_table.add(1),
                    Descriptor {
                        address: request_address + REQUEST_DATA_OFFSET as u64,
                        length: data_len as u32,
                        flags: 1 | if device_writes_data { 2 } else { 0 },
                        next: 2,
                    },
                );
            }
            write_volatile(
                descriptor_table.add(status_index),
                Descriptor {
                    address: request_address + REQUEST_STATUS_OFFSET as u64,
                    length: 1,
                    flags: 2,
                    next: 0,
                },
            );
        }

        let lease = request
            .handoff_to_device()
            .map_err(|_| BlockIoError::DeviceFailure)?;
        let available = unsafe { queue.add(self.available_offset) };
        let available_index = unsafe { read_volatile(available.add(2).cast::<u16>()) };
        let slot = available_index % self.queue_size;
        unsafe {
            write_volatile(available.add(4 + usize::from(slot) * 2).cast::<u16>(), 0);
            fence(Ordering::Release);
            write_volatile(
                available.add(2).cast::<u16>(),
                available_index.wrapping_add(1),
            );
        }
        #[cfg(feature = "probe-storage")]
        let notify_device = !core::mem::take(&mut self.suppress_next_notify);
        #[cfg(not(feature = "probe-storage"))]
        let notify_device = true;
        if notify_device {
            unsafe { io::write_u16(self.io_base + 0x10, 0) };
        }

        let used_index_pointer = unsafe { queue.add(USED_OFFSET + 2).cast::<u16>() };
        let expected_index = self.last_used_index.wrapping_add(1);
        let mut completed = false;
        for _ in 0..POLL_LIMIT {
            let used_index = unsafe { read_volatile(used_index_pointer) };
            if used_index == expected_index {
                fence(Ordering::Acquire);
                completed = true;
                break;
            }
            spin_loop();
        }
        if !completed {
            let quiesced =
                reset_device_registers(self.address, self.io_base, self.saved_command, false);
            self.started = false;
            self.stopped = quiesced;
            if quiesced {
                // SAFETY: The device reset was observed and PCI bus mastering
                // was cleared before this request frame is returned to the CPU.
                unsafe { lease.complete_after_device_quiesced() };
            } else {
                // Reset could not be confirmed: abandon the lease so the
                // request frame stays device-owned and is never reclaimed.
                let _ = lease;
            }
            return Err(BlockIoError::TimedOut);
        }
        self.last_used_index = expected_index;
        // Read the used element for *this* completion: slot
        // `(expected_index - 1) % queue_size`. Always reading slot 0 (the old
        // behaviour) validated a stale entry after the first ring wrap.
        let used_slot = usize::from(expected_index.wrapping_sub(1) % self.queue_size);
        let used_element = unsafe { queue.add(USED_OFFSET + 4 + used_slot * 8) };
        let used_element_id = unsafe { read_volatile(used_element.cast::<u32>()) };
        let used_length = unsafe { read_volatile(used_element.add(4).cast::<u32>()) };
        // Completion was observed in the used ring; the device cannot continue
        // accessing this request's descriptors.
        unsafe { lease.complete_after_device_quiesced() };
        if used_element_id != 0 {
            return Err(BlockIoError::DeviceFailure);
        }
        // The used length must cover exactly the device-written bytes: the
        // data sector for reads, plus the status byte. Anything else (short
        // transfer, wrong descriptor chain) is a device failure even if the
        // status byte later reads zero.
        let expected_used_length = (if device_writes_data { data_len } else { 0 }) as u32 + 1;
        if used_length != expected_used_length {
            return Err(BlockIoError::DeviceFailure);
        }
        let status = unsafe {
            self.request_virtual
                .add(REQUEST_STATUS_OFFSET)
                .read_volatile()
        };
        if status != 0 {
            return Err(BlockIoError::DeviceFailure);
        }
        Ok(())
    }
}

impl BlockDevice for VirtioBlkDevice {
    fn geometry(&self) -> BlockGeometry {
        self.geometry
    }

    unsafe fn read_blocks_unchecked(
        &mut self,
        lba: u64,
        output: &mut [u8],
    ) -> Result<(), BlockIoError> {
        if output.len() != 512 {
            return Err(BlockIoError::OutOfRange);
        }
        self.submit_request(VIRTIO_BLK_T_IN, lba, output.len(), true)?;
        // SAFETY: The successful request completion returned CPU ownership of
        // this validated allocator-owned frame before the output copy.
        unsafe {
            core::ptr::copy_nonoverlapping(
                self.request_virtual.add(REQUEST_DATA_OFFSET),
                output.as_mut_ptr(),
                output.len(),
            )
        };
        Ok(())
    }
}

impl WritableBlockDevice for VirtioBlkDevice {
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
        if self.write_protected {
            return Err(BlockIoError::WriteProtected);
        }
        if input.len() != 512 {
            return Err(BlockIoError::OutOfRange);
        }
        let request = self.request.as_ref().ok_or(BlockIoError::DeviceFailure)?;
        request.frame().map_err(|_| BlockIoError::DeviceFailure)?;
        // SAFETY: The request frame is allocator-owned, CPU-owned, and sized for
        // one sector plus the request/status metadata.
        unsafe {
            core::ptr::copy_nonoverlapping(
                input.as_ptr(),
                self.request_virtual.add(REQUEST_DATA_OFFSET),
                input.len(),
            )
        };
        self.submit_request(VIRTIO_BLK_T_OUT, lba, input.len(), false)
    }

    fn flush(&mut self) -> Result<(), BlockIoError> {
        if !self.flush_supported {
            return Err(BlockIoError::FlushUnsupported);
        }
        // A flush request has no data payload and uses the same allocator-owned
        // request/status frame as ordinary block requests.
        self.submit_request(VIRTIO_BLK_T_FLUSH, 0, 0, false)
    }
}

impl Drop for VirtioBlkDevice {
    fn drop(&mut self) {
        if !self.stopped {
            // If reset cannot be confirmed the retained frame tokens are still
            // dropped without allocator return, intentionally leaking the RAM.
            self.stopped =
                reset_device_registers(self.address, self.io_base, self.saved_command, false);
            self.started = false;
        }
    }
}

unsafe fn pci_read_u32(address: PciAddress, offset: u8) -> Result<u32, VirtioBlkError> {
    if offset & 3 != 0 {
        return Err(VirtioBlkError::InvalidBar);
    }
    let config = pci_config_address(address, offset)?;
    unsafe { io::write_u32(PCI_CONFIG_ADDRESS, config) };
    Ok(unsafe { io::read_u32(PCI_CONFIG_DATA + u16::from(offset & 3)) })
}

unsafe fn pci_read_u16(address: PciAddress, offset: u8) -> Result<u16, VirtioBlkError> {
    if offset & 1 != 0 {
        return Err(VirtioBlkError::InvalidBar);
    }
    let config = pci_config_address(address, offset)?;
    unsafe { io::write_u32(PCI_CONFIG_ADDRESS, config) };
    Ok(unsafe { io::read_u16(PCI_CONFIG_DATA + u16::from(offset & 2)) })
}

unsafe fn pci_write_u16(address: PciAddress, offset: u8, value: u16) -> Result<(), VirtioBlkError> {
    if offset & 1 != 0 {
        return Err(VirtioBlkError::InvalidBar);
    }
    let config = pci_config_address(address, offset)?;
    unsafe { io::write_u32(PCI_CONFIG_ADDRESS, config) };
    unsafe { io::write_u16(PCI_CONFIG_DATA + u16::from(offset & 2), value) };
    Ok(())
}

fn pci_config_address(address: PciAddress, offset: u8) -> Result<u32, VirtioBlkError> {
    if address.segment_group != 0 || address.device >= 32 || address.function >= 8 {
        return Err(VirtioBlkError::UnsupportedPciAddress);
    }
    Ok(0x8000_0000
        | (u32::from(address.bus) << 16)
        | (u32::from(address.device) << 11)
        | (u32::from(address.function) << 8)
        | u32::from(offset & !3))
}

fn address_fits_32_bits(address: u64) -> bool {
    address & (FRAME_SIZE - 1) == 0
        && address
            .checked_add(FRAME_SIZE - 1)
            .is_some_and(|end| end <= u64::from(u32::MAX))
}

fn reset_device_registers(
    address: PciAddress,
    io_base: u16,
    saved_command: u16,
    keep_io_enabled: bool,
) -> bool {
    unsafe { io::write_u8(io_base + 0x12, 0) };
    let mut reset = false;
    for _ in 0..RESET_POLL_LIMIT {
        if unsafe { io::read_u8(io_base + 0x12) } == 0 {
            reset = true;
            break;
        }
        spin_loop();
    }
    if !reset {
        return false;
    }
    let io_command = if keep_io_enabled {
        saved_command | PCI_COMMAND_IO
    } else {
        saved_command
    };
    // INTx disable is always forced: this driver is polled-only and must not
    // leave a level-triggered interrupt asserted on a shared pin.
    let safe_command = (io_command | PCI_COMMAND_INTX_DISABLE) & !PCI_COMMAND_BUS_MASTER;
    if unsafe { pci_write_u16(address, 0x04, safe_command) }.is_err() {
        return false;
    }
    matches!(unsafe { pci_read_u16(address, 0x04) }, Ok(command)
        if command & PCI_COMMAND_BUS_MASTER == 0
            && (!keep_io_enabled || command & PCI_COMMAND_IO != 0))
}

fn release_frame(allocator: &mut FrameAllocator, frame: Frame) {
    let _ = allocator.deallocate(frame);
}
