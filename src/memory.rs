//! Allocation-free validation for virtual addresses and physical memory maps.

/// Limine's memory-map type for ordinary usable RAM.
pub const MEMORY_MAP_USABLE: u64 = 0;
/// Maximum number of memory regions retained in the boot snapshot.
pub const MAX_MEMORY_REGIONS: usize = 256;
/// Minimum x86_64 initial stack size guaranteed by the Limine protocol.
pub const LIMINE_X86_64_MIN_STACK_SIZE: u64 = 64 * 1024;

/// Check whether an address is canonical for a sign-extended virtual width.
///
/// Widths outside `1..=64` are rejected. A 64-bit width accepts every address.
pub const fn is_canonical_virtual_address(address: u64, address_bits: u8) -> bool {
    if address_bits == 0 || address_bits > 64 {
        return false;
    }
    if address_bits == 64 {
        return true;
    }

    let sign_bit = (address >> (address_bits - 1)) & 1;
    let upper_bits = address >> address_bits;
    let expected_upper_bits = if sign_bit == 0 {
        0
    } else {
        u64::MAX >> address_bits
    };
    upper_bits == expected_upper_bits
}

/// Check that a non-empty half-open physical range fits an address width.
pub const fn physical_range_fits_address_width(start: u64, end: u64, address_bits: u8) -> bool {
    if start >= end || address_bits == 0 || address_bits > 64 {
        return false;
    }
    address_bits == 64 || end <= (1u64 << address_bits)
}

/// Return the physical end of the linker-defined kernel image span, if valid.
///
/// Limine reports the load bases while the linker supplies the virtual span.
/// This validates that both sources agree on the virtual base and that the
/// relocated half-open physical range fits the known address widths.
pub const fn kernel_image_physical_end(
    physical_base: u64,
    reported_virtual_base: u64,
    linked_virtual_start: u64,
    linked_virtual_end: u64,
    physical_bits: Option<u8>,
    virtual_bits: u8,
) -> Option<u64> {
    if linked_virtual_start != reported_virtual_base
        || linked_virtual_start >= linked_virtual_end
        || physical_base & 0xfff != 0
        || linked_virtual_start & 0xfff != 0
    {
        return None;
    }

    let virtual_last = linked_virtual_end - 1;
    if !is_canonical_virtual_address(linked_virtual_start, virtual_bits)
        || !is_canonical_virtual_address(virtual_last, virtual_bits)
    {
        return None;
    }
    let sign_bit = 1u64 << (virtual_bits - 1);
    if linked_virtual_start & sign_bit != virtual_last & sign_bit {
        return None;
    }

    let image_size = linked_virtual_end - linked_virtual_start;
    let Some(physical_end) = physical_base.checked_add(image_size) else {
        return None;
    };
    if let Some(bits) = physical_bits
        && !physical_range_fits_address_width(physical_base, physical_end, bits)
    {
        return None;
    }
    Some(physical_end)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KernelImageVirtualSegments {
    pub text: (u64, u64),
    pub rodata: (u64, u64),
    pub data: (u64, u64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KernelImageSegment {
    pub virtual_start: u64,
    pub virtual_end: u64,
    pub physical_start: u64,
    pub physical_end: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KernelImageSegments {
    pub text: KernelImageSegment,
    pub rodata: KernelImageSegment,
    pub data: KernelImageSegment,
}

/// Validate page-aligned PT_LOAD mapping spans and translate them to physical ranges.
///
/// The three spans must be contiguous, ordered text/rodata/data ranges that cover
/// the linker-defined image after rounding its final byte to a 4 KiB boundary.
/// This validates linker metadata; it does not prove that inherited page tables
/// map these ranges or that their backing frames are owned by Rustix.
pub const fn kernel_image_segments(
    physical_base: u64,
    reported_virtual_base: u64,
    image_virtual_start: u64,
    image_virtual_end: u64,
    virtual_segments: KernelImageVirtualSegments,
    physical_bits: Option<u8>,
    virtual_bits: u8,
) -> Option<KernelImageSegments> {
    let Some(_) = kernel_image_physical_end(
        physical_base,
        reported_virtual_base,
        image_virtual_start,
        image_virtual_end,
        physical_bits,
        virtual_bits,
    ) else {
        return None;
    };

    let (text_start, text_end) = virtual_segments.text;
    let (rodata_start, rodata_end) = virtual_segments.rodata;
    let (data_start, data_end) = virtual_segments.data;
    if text_start != image_virtual_start
        || text_start >= text_end
        || text_end != rodata_start
        || rodata_start >= rodata_end
        || rodata_end != data_start
        || data_start >= image_virtual_end
        || image_virtual_end > data_end
    {
        return None;
    }

    let Some(rounded_image_end) = image_virtual_end.checked_add(0xfff) else {
        return None;
    };
    let rounded_image_end = rounded_image_end & !0xfff;
    if data_end != rounded_image_end
        || text_start & 0xfff != 0
        || text_end & 0xfff != 0
        || rodata_start & 0xfff != 0
        || rodata_end & 0xfff != 0
        || data_start & 0xfff != 0
        || data_end & 0xfff != 0
    {
        return None;
    }

    let mapped_last_virtual = data_end - 1;
    if !is_canonical_virtual_address(image_virtual_start, virtual_bits)
        || !is_canonical_virtual_address(mapped_last_virtual, virtual_bits)
    {
        return None;
    }
    if virtual_bits < 64
        && ((image_virtual_start ^ mapped_last_virtual) & (1u64 << (virtual_bits - 1))) != 0
    {
        return None;
    }

    let Some(mapped_physical_end) = physical_base.checked_add(data_end - image_virtual_start)
    else {
        return None;
    };
    if let Some(bits) = physical_bits
        && !physical_range_fits_address_width(physical_base, mapped_physical_end, bits)
    {
        return None;
    }

    let Some(text_physical_start) = physical_base.checked_add(text_start - image_virtual_start)
    else {
        return None;
    };
    let Some(text_physical_end) = physical_base.checked_add(text_end - image_virtual_start) else {
        return None;
    };
    let Some(rodata_physical_start) = physical_base.checked_add(rodata_start - image_virtual_start)
    else {
        return None;
    };
    let Some(rodata_physical_end) = physical_base.checked_add(rodata_end - image_virtual_start)
    else {
        return None;
    };
    let Some(data_physical_start) = physical_base.checked_add(data_start - image_virtual_start)
    else {
        return None;
    };

    Some(KernelImageSegments {
        text: KernelImageSegment {
            virtual_start: text_start,
            virtual_end: text_end,
            physical_start: text_physical_start,
            physical_end: text_physical_end,
        },
        rodata: KernelImageSegment {
            virtual_start: rodata_start,
            virtual_end: rodata_end,
            physical_start: rodata_physical_start,
            physical_end: rodata_physical_end,
        },
        data: KernelImageSegment {
            virtual_start: data_start,
            virtual_end: data_end,
            physical_start: data_physical_start,
            physical_end: mapped_physical_end,
        },
    })
}

/// Derive the requested initial x86_64 stack span below Limine's entry RSP.
///
/// The SysV entry stack has an 8-byte return-address slot, so `entry_rsp + 8`
/// is the exclusive top. The requested span must be at least the protocol's
/// 64 KiB minimum; callers should pass the size actually requested from Limine.
pub const fn limine_x86_64_stack_bounds(
    entry_rsp: u64,
    virtual_bits: u8,
    stack_size: u64,
) -> Option<(u64, u64)> {
    if entry_rsp & 0xf != 8 {
        return None;
    }
    let Some(stack_end) = entry_rsp.checked_add(8) else {
        return None;
    };
    if stack_size < LIMINE_X86_64_MIN_STACK_SIZE {
        return None;
    }
    let Some(stack_start) = stack_end.checked_sub(stack_size) else {
        return None;
    };
    let stack_last = stack_end - 1;
    if !is_canonical_virtual_address(stack_start, virtual_bits)
        || !is_canonical_virtual_address(stack_last, virtual_bits)
    {
        return None;
    }
    let sign_bit = 1u64 << (virtual_bits - 1);
    if stack_start & sign_bit != stack_last & sign_bit {
        return None;
    }
    Some((stack_start, stack_end))
}

/// Validate the page-rounded HHDM span for one Limine base-revision-3 region.
///
/// `physical_bits` is `None` only when CPUID does not report the width. This
/// checks arithmetic and canonicality, not whether the inherited page tables
/// actually contain the mapping.
pub const fn limine_v3_hhdm_range_is_valid(
    offset: u64,
    physical_start: u64,
    physical_end: u64,
    physical_bits: Option<u8>,
    virtual_bits: u8,
) -> bool {
    const PAGE_SIZE: u64 = 4096;
    const PAGE_MASK: u64 = !(PAGE_SIZE - 1);

    if physical_start >= physical_end
        || offset & (PAGE_SIZE - 1) != 0
        || (virtual_bits != 48 && virtual_bits != 57)
        || !is_canonical_virtual_address(offset, virtual_bits)
    {
        return false;
    }
    if let Some(bits) = physical_bits
        && !physical_range_fits_address_width(physical_start, physical_end, bits)
    {
        return false;
    }

    let mapped_start = physical_start & PAGE_MASK;
    let Some(rounded_end) = physical_end.checked_add(PAGE_SIZE - 1) else {
        return false;
    };
    let mapped_end = rounded_end & PAGE_MASK;
    if mapped_start >= mapped_end {
        return false;
    }
    if let Some(bits) = physical_bits
        && !physical_range_fits_address_width(mapped_start, mapped_end, bits)
    {
        return false;
    }

    let Some(virtual_start) = offset.checked_add(mapped_start) else {
        return false;
    };
    let Some(virtual_last) = offset.checked_add(mapped_end - 1) else {
        return false;
    };
    if !is_canonical_virtual_address(virtual_start, virtual_bits)
        || !is_canonical_virtual_address(virtual_last, virtual_bits)
    {
        return false;
    }

    let sign_bit = 1u64 << (virtual_bits - 1);
    virtual_start & sign_bit == virtual_last & sign_bit
}

/// Classification of a physical memory region from the Limine memory map.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegionKind {
    Usable,
    Reserved,
    AcpiReclaimable,
    AcpiNvs,
    BadMemory,
    BootloaderReclaimable,
    ExecutableAndModules,
    Framebuffer,
    Unknown(u64),
}

impl RegionKind {
    /// Whether Limine base revision 3 includes this type in the HHDM.
    pub const fn is_mapped_by_limine_v3_hhdm(self) -> bool {
        matches!(
            self,
            Self::Usable
                | Self::BootloaderReclaimable
                | Self::ExecutableAndModules
                | Self::Framebuffer
        )
    }

    const fn from_limine(kind: u64) -> Self {
        match kind {
            0 => Self::Usable,
            1 => Self::Reserved,
            2 => Self::AcpiReclaimable,
            3 => Self::AcpiNvs,
            4 => Self::BadMemory,
            5 => Self::BootloaderReclaimable,
            6 => Self::ExecutableAndModules,
            7 => Self::Framebuffer,
            unknown => Self::Unknown(unknown),
        }
    }
}

/// Unvalidated region fields copied from a boot protocol response.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RawMemoryRegion {
    pub base: u64,
    pub length: u64,
    pub kind: u64,
}

/// Validated half-open physical address range `[start, end)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PhysicalRegion {
    start: u64,
    end: u64,
    kind: RegionKind,
}

impl PhysicalRegion {
    const EMPTY: Self = Self {
        start: 0,
        end: 0,
        kind: RegionKind::Unknown(0),
    };

    pub const fn start(&self) -> u64 {
        self.start
    }

    pub const fn end(&self) -> u64 {
        self.end
    }

    pub const fn length(&self) -> u64 {
        self.end - self.start
    }

    pub const fn kind(&self) -> RegionKind {
        self.kind
    }
}

/// Errors produced when a memory map is malformed or exceeds kernel capacity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemoryMapError {
    EmptyMap,
    TooManyRegions,
    EmptyRegion { index: usize },
    AddressOverflow { index: usize },
    OverlappingRegions { first: usize, second: usize },
    UsableTotalOverflow,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HhdmAddressError {
    UnknownPhysicalAddressWidth,
    EmptyRange,
    UnalignedRange,
    AddressOverflow,
    NotUsable,
    NotLimineMapped,
    InvalidHhdmRange,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AcpiSpanError {
    EmptyRange,
    AddressOverflow,
    SpanTooLarge,
    PhysicalRangeOutOfBounds,
    NotFullyAcpiBacked,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AcpiSpanAuthorization {
    AcpiTableMemory,
    LegacyRsdpReserved,
}

/// A physical ACPI-related byte span whose complete 4 KiB mapping extent has
/// explicit memory-map authorization and fits the known physical-address width.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ValidatedAcpiSpan {
    byte_start: u64,
    byte_end: u64,
    mapping_start: u64,
    mapping_end: u64,
    authorization: AcpiSpanAuthorization,
}

impl ValidatedAcpiSpan {
    pub const fn byte_start(self) -> u64 {
        self.byte_start
    }

    pub const fn byte_end(self) -> u64 {
        self.byte_end
    }

    pub const fn mapping_start(self) -> u64 {
        self.mapping_start
    }

    pub const fn mapping_end(self) -> u64 {
        self.mapping_end
    }

    /// Whether one aligned 4 KiB physical page is fully covered by this span's
    /// validated page-rounded mapping extent.
    pub fn contains_mapping_page(self, physical_page: u64) -> bool {
        if physical_page & 0xfff != 0 {
            return false;
        }
        let Some(page_end) = physical_page.checked_add(4096) else {
            return false;
        };
        let authorization_contains_page = match self.authorization {
            AcpiSpanAuthorization::AcpiTableMemory => true,
            AcpiSpanAuthorization::LegacyRsdpReserved => {
                physical_page >= 0x80_000 && page_end <= 0x10_0000
            }
        };
        authorization_contains_page
            && physical_page >= self.mapping_start
            && page_end <= self.mapping_end
    }
}

/// Errors from validating a physical page span for MMIO mapping.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MmioSpanError {
    EmptyRange,
    Misaligned,
    AddressOverflow,
    PhysicalRangeOutOfBounds,
    /// The page overlaps a known memory-map region not permitted for MMIO.
    OverlapsNonMmioMemory,
}

/// A physical range authorized for MMIO mapping: page-aligned, fits the known
/// physical-address width, and does not intersect a known memory-map region
/// other than `Reserved` or `Unknown`. Unreported ranges are also permitted.
///
/// This does not prove the range is device space (firmware could omit a RAM
/// range from the map); callers must only use validated platform/device data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ValidatedMmioSpan {
    mapping_start: u64,
    mapping_end: u64,
}

impl ValidatedMmioSpan {
    pub const fn mapping_start(self) -> u64 {
        self.mapping_start
    }

    pub const fn mapping_end(self) -> u64 {
        self.mapping_end
    }

    /// Whether one aligned 4 KiB physical page is fully covered by this span.
    pub fn contains_mapping_page(self, physical_page: u64) -> bool {
        const PAGE_SIZE: u64 = 4096;
        physical_page & (PAGE_SIZE - 1) == 0
            && physical_page
                .checked_add(PAGE_SIZE)
                .is_some_and(|page_end| {
                    physical_page >= self.mapping_start && page_end <= self.mapping_end
                })
    }
}

/// Validated, allocation-free snapshot of the physical memory map.
#[derive(Debug, PartialEq, Eq)]
pub struct MemoryMap {
    regions: [PhysicalRegion; MAX_MEMORY_REGIONS],
    region_count: usize,
    usable_bytes: u64,
}

impl MemoryMap {
    const EMPTY: Self = Self {
        regions: [PhysicalRegion::EMPTY; MAX_MEMORY_REGIONS],
        region_count: 0,
        usable_bytes: 0,
    };

    pub fn from_raw(regions: &[RawMemoryRegion]) -> Result<Self, MemoryMapError> {
        let mut builder = MemoryMapBuilder::new();
        for region in regions {
            builder.push(region.base, region.length, region.kind)?;
        }
        builder.finish()
    }

    pub fn regions(&self) -> &[PhysicalRegion] {
        &self.regions[..self.region_count]
    }

    pub fn range_is_within_region_kind(&self, start: u64, end: u64, kind: RegionKind) -> bool {
        start < end
            && self
                .regions()
                .iter()
                .any(|region| region.start <= start && end <= region.end && region.kind == kind)
    }

    /// Return whether adjacent or overlapping entries of `kind` cover the full
    /// half-open range. This is useful for protocol ranges that may cross
    /// boundaries between entries of the same memory type.
    pub fn range_is_covered_by_region_kind(&self, start: u64, end: u64, kind: RegionKind) -> bool {
        if start >= end {
            return false;
        }
        let mut covered_until = start;
        while covered_until < end {
            let next_end = self
                .regions()
                .iter()
                .filter(|region| {
                    region.kind == kind
                        && region.start <= covered_until
                        && region.end > covered_until
                })
                .map(|region| region.end)
                .max();
            let Some(next_end) = next_end else {
                return false;
            };
            covered_until = next_end.min(end);
        }
        true
    }

    /// Validate one aligned 4 KiB physical page as MMIO.
    pub fn validate_mmio_page(
        &self,
        physical_address: u64,
        physical_address_bits: Option<u8>,
    ) -> Result<ValidatedMmioSpan, MmioSpanError> {
        self.validate_mmio_range(physical_address, 4096, physical_address_bits)
    }

    /// Validate a complete page-aligned physical range as MMIO. Every known
    /// overlapping memory-map region must be `Reserved` or `Unknown`; gaps are
    /// accepted as in `validate_mmio_page` and remain a platform-data trust
    /// assumption. This is metadata authorization only, not a device identity
    /// proof or a mapping operation.
    pub fn validate_mmio_range(
        &self,
        physical_start: u64,
        length: u64,
        physical_address_bits: Option<u8>,
    ) -> Result<ValidatedMmioSpan, MmioSpanError> {
        const PAGE_SIZE: u64 = 4096;

        if length == 0 {
            return Err(MmioSpanError::EmptyRange);
        }
        if physical_start & (PAGE_SIZE - 1) != 0 || length & (PAGE_SIZE - 1) != 0 {
            return Err(MmioSpanError::Misaligned);
        }
        let mapping_end = physical_start
            .checked_add(length)
            .ok_or(MmioSpanError::AddressOverflow)?;
        if physical_address_bits.is_some_and(|bits| {
            !physical_range_fits_address_width(physical_start, mapping_end, bits)
        }) {
            return Err(MmioSpanError::PhysicalRangeOutOfBounds);
        }
        for region in self.regions() {
            if region.start < mapping_end
                && physical_start < region.end
                && !matches!(region.kind, RegionKind::Reserved | RegionKind::Unknown(_))
            {
                return Err(MmioSpanError::OverlapsNonMmioMemory);
            }
        }

        Ok(ValidatedMmioSpan {
            mapping_start: physical_start,
            mapping_end,
        })
    }

    /// Check that a non-empty physical span is covered only by ACPI reclaimable
    /// or ACPI NVS regions, optionally enforcing the reported physical width.
    /// Adjacent ACPI regions may jointly cover the span; gaps and other region
    /// kinds are rejected. This checks metadata only and does not authorize a
    /// dereference or imply that the span is mapped.
    pub fn validate_acpi_span(
        &self,
        start: u64,
        length: u64,
        physical_address_bits: Option<u8>,
    ) -> Result<ValidatedAcpiSpan, AcpiSpanError> {
        const PAGE_SIZE: u64 = 4096;
        const MAX_SPAN_SIZE: u64 = 64 * 1024;

        if length == 0 {
            return Err(AcpiSpanError::EmptyRange);
        }
        if length > MAX_SPAN_SIZE {
            return Err(AcpiSpanError::SpanTooLarge);
        }
        let end = start
            .checked_add(length)
            .ok_or(AcpiSpanError::AddressOverflow)?;
        if physical_address_bits
            .is_some_and(|bits| !physical_range_fits_address_width(start, end, bits))
        {
            return Err(AcpiSpanError::PhysicalRangeOutOfBounds);
        }
        let mapping_start = start & !(PAGE_SIZE - 1);
        let mapping_end = end
            .checked_add(PAGE_SIZE - 1)
            .ok_or(AcpiSpanError::AddressOverflow)?
            & !(PAGE_SIZE - 1);
        if mapping_end <= mapping_start {
            return Err(AcpiSpanError::AddressOverflow);
        }
        if physical_address_bits.is_some_and(|bits| {
            !physical_range_fits_address_width(mapping_start, mapping_end, bits)
        }) {
            return Err(AcpiSpanError::PhysicalRangeOutOfBounds);
        }
        if !self.range_is_within_acpi_regions(mapping_start, mapping_end, physical_address_bits) {
            return Err(AcpiSpanError::NotFullyAcpiBacked);
        }

        Ok(ValidatedAcpiSpan {
            byte_start: start,
            byte_end: end,
            mapping_start,
            mapping_end,
            authorization: AcpiSpanAuthorization::AcpiTableMemory,
        })
    }

    /// Validate an RSDP span in ACPI memory or in the bounded legacy x86
    /// firmware window `[0x80000, 0x100000)`. The legacy exception is only for
    /// the RSDP itself; table addresses must use `validate_acpi_span`.
    pub fn validate_rsdp_span(
        &self,
        start: u64,
        length: u64,
        physical_address_bits: Option<u8>,
    ) -> Result<ValidatedAcpiSpan, AcpiSpanError> {
        if let Ok(span) = self.validate_acpi_span(start, length, physical_address_bits) {
            return Ok(span);
        }
        const PAGE_SIZE: u64 = 4096;
        const LEGACY_RSDP_START: u64 = 0x80_000;
        const LEGACY_RSDP_END: u64 = 0x10_0000;
        const MAX_SPAN_SIZE: u64 = 64 * 1024;

        if length == 0 {
            return Err(AcpiSpanError::EmptyRange);
        }
        if length > MAX_SPAN_SIZE {
            return Err(AcpiSpanError::SpanTooLarge);
        }
        let end = start
            .checked_add(length)
            .ok_or(AcpiSpanError::AddressOverflow)?;
        if physical_address_bits
            .is_some_and(|bits| !physical_range_fits_address_width(start, end, bits))
        {
            return Err(AcpiSpanError::PhysicalRangeOutOfBounds);
        }
        let mapping_start = start & !(PAGE_SIZE - 1);
        let mapping_end = end
            .checked_add(PAGE_SIZE - 1)
            .ok_or(AcpiSpanError::AddressOverflow)?
            & !(PAGE_SIZE - 1);
        if mapping_end <= mapping_start {
            return Err(AcpiSpanError::AddressOverflow);
        }
        if mapping_start < LEGACY_RSDP_START
            || mapping_end > LEGACY_RSDP_END
            || physical_address_bits.is_some_and(|bits| {
                !physical_range_fits_address_width(mapping_start, mapping_end, bits)
            })
            || !self.range_is_covered_by_kind(mapping_start, mapping_end, RegionKind::Reserved)
        {
            return Err(AcpiSpanError::NotFullyAcpiBacked);
        }

        Ok(ValidatedAcpiSpan {
            byte_start: start,
            byte_end: end,
            mapping_start,
            mapping_end,
            authorization: AcpiSpanAuthorization::LegacyRsdpReserved,
        })
    }

    fn range_is_covered_by_kind(&self, start: u64, end: u64, kind: RegionKind) -> bool {
        // Order-independent greedy coverage: the builder preserves loader
        // order, which need not be ascending, so never assume region order.
        self.range_is_covered_by_region_kind(start, end, kind)
    }

    pub fn range_is_within_acpi_regions(
        &self,
        start: u64,
        end: u64,
        physical_address_bits: Option<u8>,
    ) -> bool {
        if start >= end
            || physical_address_bits
                .is_some_and(|bits| !physical_range_fits_address_width(start, end, bits))
        {
            return false;
        }

        // Order-independent greedy coverage (see `range_is_covered_by_kind`):
        // repeatedly extend to the furthest end among ACPI regions covering
        // the current position, regardless of stored region order.
        let mut covered_until = start;
        while covered_until < end {
            let next_end = self
                .regions()
                .iter()
                .filter(|region| {
                    matches!(
                        region.kind,
                        RegionKind::AcpiReclaimable | RegionKind::AcpiNvs
                    ) && region.start <= covered_until
                        && region.end > covered_until
                })
                .map(|region| region.end)
                .max();
            let Some(next_end) = next_end else {
                return false;
            };
            covered_until = next_end.min(end);
        }
        true
    }

    /// Calculate the Limine base-revision-3 HHDM address of a page-aligned
    /// extent wholly contained in one region that Limine maps into the HHDM.
    ///
    /// This validates metadata and relies on the Limine handoff contract for the
    /// actual mapping; it does not inspect inherited page tables or make the
    /// returned integer safe to dereference by itself.
    pub fn limine_hhdm_address(
        &self,
        hhdm_offset: u64,
        physical_start: u64,
        length: u64,
        physical_address_bits: Option<u8>,
        virtual_address_bits: u8,
    ) -> Result<u64, HhdmAddressError> {
        const PAGE_SIZE: u64 = 4096;

        let physical_address_bits =
            physical_address_bits.ok_or(HhdmAddressError::UnknownPhysicalAddressWidth)?;
        if length == 0 {
            return Err(HhdmAddressError::EmptyRange);
        }
        if (physical_start | length) & (PAGE_SIZE - 1) != 0 {
            return Err(HhdmAddressError::UnalignedRange);
        }
        let physical_end = physical_start
            .checked_add(length)
            .ok_or(HhdmAddressError::AddressOverflow)?;
        if !self.regions().iter().any(|region| {
            region.start <= physical_start
                && physical_end <= region.end
                && region.kind.is_mapped_by_limine_v3_hhdm()
        }) {
            return Err(HhdmAddressError::NotLimineMapped);
        }
        if !limine_v3_hhdm_range_is_valid(
            hhdm_offset,
            physical_start,
            physical_end,
            Some(physical_address_bits),
            virtual_address_bits,
        ) {
            return Err(HhdmAddressError::InvalidHhdmRange);
        }
        hhdm_offset
            .checked_add(physical_start)
            .ok_or(HhdmAddressError::InvalidHhdmRange)
    }

    /// Calculate the HHDM address of a page-aligned extent wholly contained in
    /// validated `Usable` memory.
    pub fn usable_hhdm_address(
        &self,
        hhdm_offset: u64,
        physical_start: u64,
        length: u64,
        physical_address_bits: Option<u8>,
        virtual_address_bits: u8,
    ) -> Result<u64, HhdmAddressError> {
        const PAGE_SIZE: u64 = 4096;

        if length == 0 {
            return Err(HhdmAddressError::EmptyRange);
        }
        if (physical_start | length) & (PAGE_SIZE - 1) != 0 {
            return Err(HhdmAddressError::UnalignedRange);
        }
        let physical_end = physical_start
            .checked_add(length)
            .ok_or(HhdmAddressError::AddressOverflow)?;
        if !self.range_is_within_region_kind(physical_start, physical_end, RegionKind::Usable) {
            return Err(HhdmAddressError::NotUsable);
        }
        self.limine_hhdm_address(
            hhdm_offset,
            physical_start,
            length,
            physical_address_bits,
            virtual_address_bits,
        )
    }

    pub const fn usable_bytes(&self) -> u64 {
        self.usable_bytes
    }
}

/// Incremental validator used to copy loader entries without an intermediate heap.
pub struct MemoryMapBuilder {
    map: MemoryMap,
}

impl MemoryMapBuilder {
    pub const fn new() -> Self {
        Self {
            map: MemoryMap::EMPTY,
        }
    }

    pub fn push(&mut self, base: u64, length: u64, raw_kind: u64) -> Result<(), MemoryMapError> {
        let index = self.map.region_count;
        if index == MAX_MEMORY_REGIONS {
            return Err(MemoryMapError::TooManyRegions);
        }
        if length == 0 {
            return Err(MemoryMapError::EmptyRegion { index });
        }
        let end = base
            .checked_add(length)
            .ok_or(MemoryMapError::AddressOverflow { index })?;
        let kind = RegionKind::from_limine(raw_kind);

        for (other_index, other) in self.map.regions().iter().enumerate() {
            let either_allocator_range =
                matches!(kind, RegionKind::Usable | RegionKind::BootloaderReclaimable)
                    || matches!(
                        other.kind,
                        RegionKind::Usable | RegionKind::BootloaderReclaimable
                    );
            if either_allocator_range && base < other.end && other.start < end {
                return Err(MemoryMapError::OverlappingRegions {
                    first: other_index,
                    second: index,
                });
            }
        }

        let usable_bytes = add_usable_bytes(self.map.usable_bytes, raw_kind, length)
            .ok_or(MemoryMapError::UsableTotalOverflow)?;

        self.map.regions[index] = PhysicalRegion {
            start: base,
            end,
            kind,
        };
        self.map.region_count += 1;
        self.map.usable_bytes = usable_bytes;
        Ok(())
    }

    pub fn finish(self) -> Result<MemoryMap, MemoryMapError> {
        if self.map.region_count == 0 {
            Err(MemoryMapError::EmptyMap)
        } else {
            Ok(self.map)
        }
    }
}

impl Default for MemoryMapBuilder {
    fn default() -> Self {
        Self::new()
    }
}

/// Add an already-validated usable region length to a running total.
///
/// Non-usable regions leave the total unchanged. `None` signals arithmetic
/// overflow so callers can report malformed or unrepresentable maps.
pub const fn add_usable_bytes(total: u64, region_kind: u64, region_length: u64) -> Option<u64> {
    if region_kind == MEMORY_MAP_USABLE {
        total.checked_add(region_length)
    } else {
        Some(total)
    }
}

#[cfg(test)]
mod tests {
    use core::assert_eq;

    use super::{
        add_usable_bytes, is_canonical_virtual_address, kernel_image_physical_end,
        kernel_image_segments, limine_v3_hhdm_range_is_valid, limine_x86_64_stack_bounds,
        physical_range_fits_address_width, HhdmAddressError, KernelImageSegment,
        KernelImageSegments, KernelImageVirtualSegments, MemoryMap, MemoryMapBuilder,
        MemoryMapError, MmioSpanError, RawMemoryRegion, RegionKind, LIMINE_X86_64_MIN_STACK_SIZE,
        MAX_MEMORY_REGIONS, MEMORY_MAP_USABLE,
    };

    #[test]
    fn canonical_virtual_addresses_follow_the_selected_width() {
        assert!(is_canonical_virtual_address(0x0000_7fff_ffff_ffff, 48));
        assert!(!is_canonical_virtual_address(0x0000_8000_0000_0000, 48));
        assert!(is_canonical_virtual_address(0xffff_8000_0000_0000, 48));
        assert!(!is_canonical_virtual_address(0xffff_7fff_ffff_ffff, 48));

        assert!(is_canonical_virtual_address(0x00ff_ffff_ffff_ffff, 57));
        assert!(!is_canonical_virtual_address(0x0100_0000_0000_0000, 57));
        assert!(is_canonical_virtual_address(0xff00_0000_0000_0000, 57));
        assert!(!is_canonical_virtual_address(0xfeff_ffff_ffff_ffff, 57));
        assert!(!is_canonical_virtual_address(0, 0));
        assert!(!is_canonical_virtual_address(0, 65));
    }

    #[test]
    fn physical_ranges_fit_the_reported_address_width() {
        assert!(physical_range_fits_address_width(0x1000, 1 << 40, 40));
        assert!(!physical_range_fits_address_width(
            0x1000,
            (1 << 40) + 1,
            40
        ));
        assert!(!physical_range_fits_address_width(1, 1, 40));
        assert!(!physical_range_fits_address_width(0, 1, 0));
        assert!(!physical_range_fits_address_width(0, 1, 65));
        assert!(physical_range_fits_address_width(
            u64::MAX - 1,
            u64::MAX,
            64
        ));
    }

    #[test]
    fn relocates_and_validates_the_linker_defined_kernel_image_span() {
        let virtual_base = 0xffff_ffff_8000_0000;
        let virtual_end = 0xffff_ffff_8002_5050;
        assert_eq!(
            kernel_image_physical_end(
                0x0fee_3000,
                virtual_base,
                virtual_base,
                virtual_end,
                Some(40),
                48,
            ),
            Some(0x0ff0_8050)
        );
        assert_eq!(
            kernel_image_physical_end(
                0x1000,
                virtual_base + 0x1000,
                virtual_base,
                virtual_end,
                Some(40),
                48,
            ),
            None
        );
        assert_eq!(
            kernel_image_physical_end(0x1000, virtual_base, virtual_base, virtual_base, None, 48),
            None
        );
        assert_eq!(
            kernel_image_physical_end(
                0xffff_ffff_ffff_f000,
                virtual_base,
                virtual_base,
                virtual_base + 0x2000,
                None,
                48,
            ),
            None
        );
        assert_eq!(
            kernel_image_physical_end(
                0x1001,
                virtual_base,
                virtual_base,
                virtual_base + 0x1000,
                None,
                48,
            ),
            None
        );
        assert_eq!(
            kernel_image_physical_end(
                (1 << 40) - 0x1000,
                virtual_base,
                virtual_base,
                virtual_base + 0x2000,
                Some(40),
                48,
            ),
            None
        );
        assert_eq!(
            kernel_image_physical_end(
                0x1000,
                0x0000_7fff_ffff_f000,
                0x0000_7fff_ffff_f000,
                0xffff_8000_0000_1000,
                None,
                48,
            ),
            None
        );
    }

    #[test]
    fn validates_and_relocates_page_aligned_kernel_load_segments() {
        let virtual_start = 0xffff_ffff_8000_0000;
        let virtual_end = 0xffff_ffff_8000_5050;
        let segments = kernel_image_segments(
            0x20_0000,
            virtual_start,
            virtual_start,
            virtual_end,
            KernelImageVirtualSegments {
                text: (virtual_start, virtual_start + 0x2000),
                rodata: (virtual_start + 0x2000, virtual_start + 0x4000),
                data: (virtual_start + 0x4000, virtual_start + 0x6000),
            },
            Some(40),
            48,
        )
        .unwrap();

        assert_eq!(
            segments,
            KernelImageSegments {
                text: KernelImageSegment {
                    virtual_start,
                    virtual_end: virtual_start + 0x2000,
                    physical_start: 0x20_0000,
                    physical_end: 0x20_2000,
                },
                rodata: KernelImageSegment {
                    virtual_start: virtual_start + 0x2000,
                    virtual_end: virtual_start + 0x4000,
                    physical_start: 0x20_2000,
                    physical_end: 0x20_4000,
                },
                data: KernelImageSegment {
                    virtual_start: virtual_start + 0x4000,
                    virtual_end: virtual_start + 0x6000,
                    physical_start: 0x20_4000,
                    physical_end: 0x20_6000,
                },
            }
        );
    }

    #[test]
    fn rejects_invalid_page_aligned_kernel_load_segments() {
        let virtual_start = 0xffff_ffff_8000_0000;
        let virtual_end = virtual_start + 0x5050;
        let valid = KernelImageVirtualSegments {
            text: (virtual_start, virtual_start + 0x2000),
            rodata: (virtual_start + 0x2000, virtual_start + 0x4000),
            data: (virtual_start + 0x4000, virtual_start + 0x6000),
        };
        assert_eq!(
            kernel_image_segments(
                0x20_0000,
                virtual_start,
                virtual_start,
                virtual_end,
                KernelImageVirtualSegments {
                    rodata: (virtual_start + 0x3000, virtual_start + 0x4000),
                    ..valid
                },
                Some(40),
                48,
            ),
            None
        );
        assert_eq!(
            kernel_image_segments(
                0x20_0000,
                virtual_start,
                virtual_start,
                virtual_end,
                KernelImageVirtualSegments {
                    text: (virtual_start, virtual_start + 0x2001),
                    rodata: (virtual_start + 0x2001, virtual_start + 0x4000),
                    ..valid
                },
                Some(40),
                48,
            ),
            None
        );
        assert_eq!(
            kernel_image_segments(
                0x20_0000,
                virtual_start,
                virtual_start,
                virtual_end,
                KernelImageVirtualSegments {
                    data: (virtual_start + 0x4000, virtual_start + 0x5000),
                    ..valid
                },
                Some(40),
                48,
            ),
            None
        );
    }

    #[test]
    fn derives_protocol_guaranteed_initial_stack_bounds() {
        let entry_rsp = 0xffff_8000_0001_fff8;
        assert_eq!(
            limine_x86_64_stack_bounds(entry_rsp, 48, LIMINE_X86_64_MIN_STACK_SIZE),
            Some((0xffff_8000_0001_0000, 0xffff_8000_0002_0000))
        );
        assert_eq!(
            limine_x86_64_stack_bounds(0x0000_7fff_ffff_fff8, 48, LIMINE_X86_64_MIN_STACK_SIZE,),
            Some((0x0000_7fff_ffff_0000, 0x0000_8000_0000_0000))
        );
        assert_eq!(
            limine_x86_64_stack_bounds(entry_rsp, 57, LIMINE_X86_64_MIN_STACK_SIZE),
            Some((0xffff_8000_0001_0000, 0xffff_8000_0002_0000))
        );
        assert_eq!(
            limine_x86_64_stack_bounds(entry_rsp, 48, LIMINE_X86_64_MIN_STACK_SIZE - 1),
            None
        );
        let large_stack_top = 0xffff_8000_0006_0000;
        assert_eq!(
            limine_x86_64_stack_bounds(large_stack_top - 8, 48, 256 * 1024),
            Some((0xffff_8000_0002_0000, large_stack_top))
        );
        assert_eq!(
            limine_x86_64_stack_bounds(entry_rsp & !0xf, 48, LIMINE_X86_64_MIN_STACK_SIZE),
            None
        );
        assert_eq!(
            limine_x86_64_stack_bounds(u64::MAX - 7, 64, LIMINE_X86_64_MIN_STACK_SIZE),
            None
        );
        assert_eq!(
            limine_x86_64_stack_bounds(0x0000_8000_0000_0008, 48, LIMINE_X86_64_MIN_STACK_SIZE),
            None
        );
        assert_eq!(
            limine_x86_64_stack_bounds(0x10008, 48, LIMINE_X86_64_MIN_STACK_SIZE),
            Some((0x10, 0x10010))
        );
    }

    #[test]
    fn validates_page_rounded_limine_hhdm_ranges_without_accessing_them() {
        let offset = 0xffff_8000_0000_0000;
        assert!(limine_v3_hhdm_range_is_valid(
            offset,
            0x1234,
            0x2345,
            Some(40),
            48
        ));
        assert!(limine_v3_hhdm_range_is_valid(
            offset, 0x1234, 0x2345, None, 48
        ));
        assert!(!limine_v3_hhdm_range_is_valid(
            offset,
            0x1234,
            (1 << 40) + 1,
            Some(40),
            48
        ));
        assert!(!limine_v3_hhdm_range_is_valid(
            u64::MAX - 0x0fff,
            0x1000,
            0x2000,
            None,
            48
        ));
        assert!(!limine_v3_hhdm_range_is_valid(
            0x0000_8000_0000_0000,
            0x1000,
            0x2000,
            None,
            48
        ));
        assert!(!limine_v3_hhdm_range_is_valid(
            0,
            0x0000_7fff_ffff_f000,
            0x0000_8000_0000_1000,
            Some(64),
            48
        ));
        assert!(!limine_v3_hhdm_range_is_valid(
            offset, 0x1000, 0x2000, None, 46
        ));
    }

    #[test]
    fn calculates_usable_hhdm_addresses_only_for_validated_owned_ranges() {
        let map = MemoryMap::from_raw(&[
            RawMemoryRegion {
                base: 0x10_0000,
                length: 0x3000,
                kind: 0,
            },
            RawMemoryRegion {
                base: 0x10_3000,
                length: 0x1000,
                kind: 1,
            },
        ])
        .unwrap();
        let offset = 0xffff_8000_0000_0000;

        assert_eq!(
            map.usable_hhdm_address(offset, 0x10_1000, 0x1000, Some(40), 48),
            Ok(offset + 0x10_1000)
        );
        assert_eq!(
            map.usable_hhdm_address(offset, 0x10_3000, 0x1000, Some(40), 48),
            Err(HhdmAddressError::NotUsable)
        );
        assert_eq!(
            map.usable_hhdm_address(offset, 0x10_0001, 0x1000, Some(40), 48),
            Err(HhdmAddressError::UnalignedRange)
        );
        assert_eq!(
            map.usable_hhdm_address(offset, 0x10_0000, 0, Some(40), 48),
            Err(HhdmAddressError::EmptyRange)
        );
        assert_eq!(
            map.usable_hhdm_address(offset, 0x10_0000, 0x1000, None, 48),
            Err(HhdmAddressError::UnknownPhysicalAddressWidth)
        );
        assert_eq!(
            map.usable_hhdm_address(offset, !0xfff, 0x1000, Some(64), 48),
            Err(HhdmAddressError::AddressOverflow)
        );
        assert_eq!(
            map.usable_hhdm_address(0x0000_8000_0000_0000, 0x10_0000, 0x1000, Some(40), 48),
            Err(HhdmAddressError::InvalidHhdmRange)
        );
    }

    #[test]
    fn classifies_limine_v3_hhdm_region_types() {
        assert!(RegionKind::Usable.is_mapped_by_limine_v3_hhdm());
        assert!(RegionKind::BootloaderReclaimable.is_mapped_by_limine_v3_hhdm());
        assert!(RegionKind::ExecutableAndModules.is_mapped_by_limine_v3_hhdm());
        assert!(RegionKind::Framebuffer.is_mapped_by_limine_v3_hhdm());
        assert!(!RegionKind::Reserved.is_mapped_by_limine_v3_hhdm());
        assert!(!RegionKind::AcpiReclaimable.is_mapped_by_limine_v3_hhdm());
        assert!(!RegionKind::AcpiNvs.is_mapped_by_limine_v3_hhdm());
        assert!(!RegionKind::BadMemory.is_mapped_by_limine_v3_hhdm());
        assert!(!RegionKind::Unknown(99).is_mapped_by_limine_v3_hhdm());
    }

    #[test]
    fn counts_only_usable_regions() {
        assert_eq!(add_usable_bytes(4096, MEMORY_MAP_USABLE, 2048), Some(6144));
        assert_eq!(add_usable_bytes(4096, 1, 2048), Some(4096));
    }

    #[test]
    fn reports_total_overflow() {
        assert_eq!(add_usable_bytes(u64::MAX - 4, MEMORY_MAP_USABLE, 8), None);
    }

    #[test]
    fn validates_ranges_and_preserves_all_region_kinds() {
        let raw = [
            RawMemoryRegion {
                base: 0x1000,
                length: 0x2000,
                kind: 0,
            },
            RawMemoryRegion {
                base: 0x4000,
                length: 0x1000,
                kind: 5,
            },
            RawMemoryRegion {
                base: 0x5000,
                length: 0x1000,
                kind: 99,
            },
        ];
        let map = MemoryMap::from_raw(&raw).unwrap();

        assert_eq!(map.usable_bytes(), 0x2000);
        assert_eq!(map.regions()[0].start(), 0x1000);
        assert_eq!(map.regions()[0].end(), 0x3000);
        assert_eq!(map.regions()[0].length(), 0x2000);
        assert_eq!(map.regions()[0].kind(), RegionKind::Usable);
        assert_eq!(map.regions()[1].kind(), RegionKind::BootloaderReclaimable);
        assert_eq!(map.regions()[2].kind(), RegionKind::Unknown(99));
    }

    #[test]
    fn rejects_empty_zero_length_overflowing_and_overlapping_maps() {
        assert_eq!(MemoryMap::from_raw(&[]), Err(MemoryMapError::EmptyMap));
        assert_eq!(
            MemoryMap::from_raw(&[RawMemoryRegion {
                base: 0,
                length: 0,
                kind: 0
            }]),
            Err(MemoryMapError::EmptyRegion { index: 0 })
        );
        let overflowing = [RawMemoryRegion {
            base: u64::MAX - 3,
            length: 8,
            kind: 0,
        }];
        assert_eq!(
            MemoryMap::from_raw(&overflowing),
            Err(MemoryMapError::AddressOverflow { index: 0 })
        );

        let overlap = [
            RawMemoryRegion {
                base: 0x1000,
                length: 0x2000,
                kind: 0,
            },
            RawMemoryRegion {
                base: 0x2fff,
                length: 0x1000,
                kind: 1,
            },
        ];
        assert_eq!(
            MemoryMap::from_raw(&overlap),
            Err(MemoryMapError::OverlappingRegions {
                first: 0,
                second: 1
            })
        );
    }

    #[test]
    fn allows_overlapping_non_allocator_memory_map_entries() {
        let raw = [
            RawMemoryRegion {
                base: 0x1000,
                length: 0x3000,
                kind: 2,
            },
            RawMemoryRegion {
                base: 0x2000,
                length: 0x1000,
                kind: 3,
            },
        ];
        let map = MemoryMap::from_raw(&raw).unwrap();
        assert_eq!(map.regions().len(), 2);
        assert_eq!(map.usable_bytes(), 0);
    }

    #[test]
    fn range_coverage_spans_adjacent_same_kind_regions() {
        let map = MemoryMap::from_raw(&[
            RawMemoryRegion {
                base: 0x1000,
                length: 0x2000,
                kind: 5,
            },
            RawMemoryRegion {
                base: 0x3000,
                length: 0x2000,
                kind: 5,
            },
        ])
        .unwrap();
        assert!(map.range_is_covered_by_region_kind(
            0x1800,
            0x4800,
            RegionKind::BootloaderReclaimable,
        ));
        assert!(!map.range_is_covered_by_region_kind(
            0x1800,
            0x5800,
            RegionKind::BootloaderReclaimable,
        ));
    }

    #[test]
    fn checks_that_a_range_is_contained_in_one_memory_region_kind() {
        let map = MemoryMap::from_raw(&[
            RawMemoryRegion {
                base: 0x1000,
                length: 0x10000,
                kind: 5,
            },
            RawMemoryRegion {
                base: 0x20000,
                length: 0x1000,
                kind: 1,
            },
        ])
        .unwrap();
        assert!(map.range_is_within_region_kind(0x2000, 0x8000, RegionKind::BootloaderReclaimable));
        assert!(!map.range_is_within_region_kind(
            0x1000,
            0x20000,
            RegionKind::BootloaderReclaimable
        ));
        assert!(!map.range_is_within_region_kind(0x2000, 0x8000, RegionKind::Usable));
    }

    #[test]
    fn validates_acpi_spans_against_region_kinds_and_physical_width() {
        let map = MemoryMap::from_raw(&[
            RawMemoryRegion {
                base: 0x1000,
                length: 0x1000,
                kind: 2,
            },
            RawMemoryRegion {
                base: 0x2000,
                length: 0x1000,
                kind: 3,
            },
            RawMemoryRegion {
                base: 0x4000,
                length: 0x1000,
                kind: 0,
            },
        ])
        .unwrap();

        assert!(map.range_is_within_acpi_regions(0x1800, 0x2800, Some(16)));
        assert!(map.range_is_within_acpi_regions(0x1000, 0x3000, None));
        assert!(!map.range_is_within_acpi_regions(0x1800, 0x4000, None));
        assert!(!map.range_is_within_acpi_regions(0x1800, 0x2800, Some(12)));
        assert!(!map.range_is_within_acpi_regions(0x1000, 0x1000, None));

        let span = map.validate_acpi_span(0x1800, 0x900, Some(14)).unwrap();
        assert_eq!(span.byte_start(), 0x1800);
        assert_eq!(span.byte_end(), 0x2100);
        assert_eq!(span.mapping_start(), 0x1000);
        assert_eq!(span.mapping_end(), 0x3000);
        assert!(span.contains_mapping_page(0x1000));
        assert!(span.contains_mapping_page(0x2000));
        assert!(!span.contains_mapping_page(0x3000));
        assert!(!span.contains_mapping_page(0x1800));
        assert_eq!(
            map.validate_acpi_span(0x2ff0, 0x20, None),
            Err(super::AcpiSpanError::NotFullyAcpiBacked)
        );
        assert_eq!(
            map.validate_acpi_span(0x1800, 0x900, Some(13)),
            Err(super::AcpiSpanError::PhysicalRangeOutOfBounds)
        );
        assert_eq!(
            map.validate_acpi_span(u64::MAX - 15, 16, None),
            Err(super::AcpiSpanError::AddressOverflow)
        );
        assert_eq!(
            map.validate_acpi_span(0x1000, 64 * 1024 + 1, None),
            Err(super::AcpiSpanError::SpanTooLarge)
        );
    }

    #[test]
    fn acpi_coverage_is_independent_of_region_order() {
        // Loader order is preserved in the snapshot and need not be ascending;
        // coverage must not assume sorted regions.
        let map = MemoryMap::from_raw(&[
            RawMemoryRegion {
                base: 0x2000,
                length: 0x1000,
                kind: 3,
            },
            RawMemoryRegion {
                base: 0x4000,
                length: 0x1000,
                kind: 0,
            },
            RawMemoryRegion {
                base: 0x1000,
                length: 0x1000,
                kind: 2,
            },
        ])
        .unwrap();

        assert!(map.range_is_within_acpi_regions(0x1000, 0x3000, None));
        assert!(map.range_is_within_acpi_regions(0x1800, 0x2800, None));
        // The hole at 0x3000..0x4000 is not ACPI-backed in any order.
        assert!(!map.range_is_within_acpi_regions(0x1000, 0x4000, None));
        assert!(!map.range_is_within_acpi_regions(0x2000, 0x5000, None));
    }

    #[test]
    fn validates_legacy_rsdp_only_inside_reserved_firmware_window() {
        let map = MemoryMap::from_raw(&[
            RawMemoryRegion {
                base: 0x80_000,
                length: 0x80_000,
                kind: 1,
            },
            RawMemoryRegion {
                base: 0x10_0000,
                length: 0x1000,
                kind: 2,
            },
        ])
        .unwrap();
        let span = map.validate_rsdp_span(0xf5290, 20, Some(36)).unwrap();
        assert_eq!(span.mapping_start(), 0xf5000);
        assert_eq!(span.mapping_end(), 0xf6000);
        assert!(span.contains_mapping_page(0xf5000));
        assert!(!span.contains_mapping_page(0x100000));
        assert_eq!(
            map.validate_rsdp_span(0x7fff0, 32, Some(36)),
            Err(super::AcpiSpanError::NotFullyAcpiBacked)
        );
        assert_eq!(
            map.validate_rsdp_span(0xffff0, 32, Some(36)),
            Err(super::AcpiSpanError::NotFullyAcpiBacked)
        );
        assert_eq!(
            map.validate_rsdp_span(0xf5290, 20, Some(19)),
            Err(super::AcpiSpanError::PhysicalRangeOutOfBounds)
        );
    }

    #[test]
    fn mmio_page_validation_rejects_ram_and_accepts_device_space() {
        let map = MemoryMap::from_raw(&[
            RawMemoryRegion {
                base: 0x10_0000,
                length: 0x1000,
                kind: 0, // Usable
            },
            RawMemoryRegion {
                base: 0x20_0000,
                length: 0x1000,
                kind: 6, // ExecutableAndModules
            },
            RawMemoryRegion {
                base: 0x30_0000,
                length: 0x1000,
                kind: 5, // BootloaderReclaimable
            },
            RawMemoryRegion {
                base: 0x40_0000,
                length: 0x1000,
                kind: 2, // AcpiReclaimable
            },
            RawMemoryRegion {
                base: 0x50_0000,
                length: 0x1000,
                kind: 3, // AcpiNvs
            },
            RawMemoryRegion {
                base: 0x60_0000,
                length: 0x1000,
                kind: 7, // Framebuffer
            },
            RawMemoryRegion {
                base: 0x70_0000,
                length: 0x1000,
                kind: 4, // BadMemory
            },
            RawMemoryRegion {
                base: 0x80_0000,
                length: 0x1000,
                kind: 42, // Unknown
            },
            RawMemoryRegion {
                base: 0xfee0_0000,
                length: 0x1000,
                kind: 1, // Reserved (device space)
            },
        ])
        .unwrap();

        assert_eq!(
            map.validate_mmio_page(0x10_0000, Some(52)),
            Err(MmioSpanError::OverlapsNonMmioMemory)
        );
        assert_eq!(
            map.validate_mmio_page(0x20_0000, Some(52)),
            Err(MmioSpanError::OverlapsNonMmioMemory)
        );
        assert_eq!(
            map.validate_mmio_page(0x30_0000, Some(52)),
            Err(MmioSpanError::OverlapsNonMmioMemory)
        );
        for address in [0x40_0000, 0x50_0000, 0x60_0000, 0x70_0000] {
            assert_eq!(
                map.validate_mmio_page(address, Some(52)),
                Err(MmioSpanError::OverlapsNonMmioMemory),
                "known non-MMIO region at {address:#x} must not be authorized"
            );
        }
        assert!(map.validate_mmio_page(0x80_0000, Some(52)).is_ok());
        assert!(map.validate_mmio_page(0xfee0_0000, Some(52)).is_ok());
        // A page beyond every reported region (device space) is acceptable.
        assert!(map.validate_mmio_page(0x1000_0000_0000, Some(52)).is_ok());
        // Misaligned pages and pages beyond the physical width are rejected.
        assert_eq!(
            map.validate_mmio_page(0xfee0_0001, Some(52)),
            Err(MmioSpanError::Misaligned)
        );
        assert_eq!(
            map.validate_mmio_page(0xfee0_0000, Some(12)),
            Err(MmioSpanError::PhysicalRangeOutOfBounds)
        );
    }

    #[test]
    fn mmio_range_validation_checks_full_ecam_extent_and_page_membership() {
        let reserved_map = MemoryMap::from_raw(&[RawMemoryRegion {
            base: 0x1000_0000,
            length: 0x20_0000,
            kind: 1, // Reserved
        }])
        .unwrap();
        let span = reserved_map
            .validate_mmio_range(0x1000_0000, 0x20_0000, Some(36))
            .unwrap();
        assert!(span.contains_mapping_page(0x1000_0000));
        assert!(span.contains_mapping_page(0x101f_f000));
        assert!(!span.contains_mapping_page(0x1020_0000));
        assert!(!span.contains_mapping_page(0x1000_0001));

        assert_eq!(
            reserved_map.validate_mmio_range(0x1000_0000, 0, Some(36)),
            Err(MmioSpanError::EmptyRange)
        );
        assert_eq!(
            reserved_map.validate_mmio_range(0x1000_0001, 0x1000, Some(36)),
            Err(MmioSpanError::Misaligned)
        );
        assert_eq!(
            reserved_map.validate_mmio_range(0x1000_0000, 0x1001, Some(36)),
            Err(MmioSpanError::Misaligned)
        );
        assert_eq!(
            reserved_map.validate_mmio_range(u64::MAX - 0xfff, 0x2000, Some(64)),
            Err(MmioSpanError::AddressOverflow)
        );
        assert_eq!(
            reserved_map.validate_mmio_range(0x1000_0000, 0x20_0000, Some(28)),
            Err(MmioSpanError::PhysicalRangeOutOfBounds)
        );

        let ram_overlap = MemoryMap::from_raw(&[
            RawMemoryRegion {
                base: 0x1000_0000,
                length: 0x1000,
                kind: 1, // Reserved
            },
            RawMemoryRegion {
                base: 0x1000_1000,
                length: 0x1000,
                kind: 0, // Usable
            },
        ])
        .unwrap();
        assert_eq!(
            ram_overlap.validate_mmio_range(0x1000_0000, 0x2000, Some(36)),
            Err(MmioSpanError::OverlapsNonMmioMemory)
        );
    }

    #[test]
    fn accepts_adjacent_ranges_and_rejects_excess_entries() {
        let adjacent = [
            RawMemoryRegion {
                base: 0x1000,
                length: 0x1000,
                kind: 0,
            },
            RawMemoryRegion {
                base: 0x2000,
                length: 0x1000,
                kind: 1,
            },
        ];
        assert!(MemoryMap::from_raw(&adjacent).is_ok());

        let mut builder = MemoryMapBuilder::new();
        for index in 0..MAX_MEMORY_REGIONS {
            builder.push((index as u64) * 0x2000, 0x1000, 1).unwrap();
        }
        assert_eq!(
            builder.push(0x1_0000_0000, 0x1000, 1),
            Err(MemoryMapError::TooManyRegions)
        );
    }
}
