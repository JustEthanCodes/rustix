//! CPUID-gated RDSEED input for the kernel's software CSPRNG.

use core::arch::asm;
use core::arch::x86_64::{__cpuid, __cpuid_count};
use rustix_kernel::random::{Csprng, EntropyError, EntropySource, RandomError, CSPRNG_SEED_BYTES};
use rustix_kernel::sync::IrqSpinLock;

const CPUID_RDSEED: u32 = 1 << 18;
const RDSEED_RETRIES: usize = 100;

/// The entropy source lives beside the generator for the life of the
/// process so its stuck-at-repeated-word detection (`previous_word`)
/// persists across reseeds in separate `fill_bytes` calls. Constructing a
/// fresh source per call (the old behaviour) reset that history at every
/// reseed boundary, hiding a source that repeats words across seeds.
static CSPRNG: IrqSpinLock<Option<(Csprng, CpuEntropySource)>> = IrqSpinLock::new(None);

pub struct CpuEntropySource {
    previous_word: Option<u64>,
}

impl CpuEntropySource {
    pub fn new() -> Result<Self, RandomError> {
        let max_basic_leaf = __cpuid(0).eax;
        if max_basic_leaf < 7 || __cpuid_count(7, 0).ebx & CPUID_RDSEED == 0 {
            return Err(RandomError::EntropyUnavailable);
        }
        Ok(Self {
            previous_word: None,
        })
    }
}

impl EntropySource for CpuEntropySource {
    fn fill_seed(&mut self, seed: &mut [u8; CSPRNG_SEED_BYTES]) -> Result<(), EntropyError> {
        for chunk in seed.chunks_exact_mut(core::mem::size_of::<u64>()) {
            let mut word = None;
            for _ in 0..RDSEED_RETRIES {
                if let Some(value) = unsafe { read_rdseed() } {
                    word = Some(value);
                    break;
                }
            }
            let Some(value) = word else {
                return Err(EntropyError::Failed);
            };
            if self.previous_word == Some(value) {
                return Err(EntropyError::Failed);
            }
            chunk.copy_from_slice(&value.to_le_bytes());
            self.previous_word = Some(value);
        }
        if seed.iter().all(|byte| *byte == 0) {
            return Err(EntropyError::Failed);
        }
        Ok(())
    }
}

/// Initialize the global CSPRNG. Failure leaves it unavailable; boot may continue.
pub fn initialize() -> Result<(), RandomError> {
    let mut source = CpuEntropySource::new()?;
    let generator = Csprng::from_entropy(&mut source)?;
    let mut current = CSPRNG.lock();
    if current.is_some() {
        return Err(RandomError::AlreadyInitialized);
    }
    // Keep the source (and its duplicate-word history) with the generator.
    *current = Some((generator, source));
    Ok(())
}

/// Fill a bounded buffer or return an error without a predictable fallback.
pub fn fill_bytes(output: &mut [u8]) -> Result<(), RandomError> {
    let mut current = CSPRNG.lock();
    let (generator, source) = current.as_mut().ok_or(RandomError::NotInitialized)?;
    generator.try_fill_bytes(source, output)
}

/// Read one RDSEED word after CPUID has confirmed instruction support.
///
/// # Safety
/// The caller must establish RDSEED support through CPUID before executing this
/// instruction. A clear carry flag means the hardware did not provide a word.
unsafe fn read_rdseed() -> Option<u64> {
    let value: u64;
    let succeeded: u8;
    // SAFETY: The caller checks CPUID.7.0:EBX.RDSEED before calling; RDSEED
    // writes the result and sets CF to report whether fresh seed material exists.
    unsafe {
        asm!(
            "rdseed {value}",
            "setc {succeeded}",
            value = out(reg) value,
            succeeded = out(reg_byte) succeeded,
            options(nomem, nostack)
        );
    }
    (succeeded != 0).then_some(value)
}
