//! Bounded ChaCha20-based CSPRNG service with explicit entropy-source failures.
//!
//! The generator is only as trustworthy as its seed source. Kernel callers must
//! propagate errors and must not replace unavailable entropy with timestamps or
//! other predictable values.

use rand_chacha::ChaCha20Rng;
use rand_core::{Rng, SeedableRng};

pub const CSPRNG_SEED_BYTES: usize = 32;
pub const CSPRNG_MAX_REQUEST_BYTES: usize = 4096;
pub const CSPRNG_RESEED_INTERVAL_BYTES: usize = 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntropyError {
    Unavailable,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RandomError {
    EntropyUnavailable,
    EntropyFailure,
    AlreadyInitialized,
    NotInitialized,
    RequestTooLarge,
}

/// A source that can provide a complete 256-bit seed or fail without claiming success.
pub trait EntropySource {
    fn fill_seed(&mut self, seed: &mut [u8; CSPRNG_SEED_BYTES]) -> Result<(), EntropyError>;
}

pub struct Csprng {
    generator: ChaCha20Rng,
    bytes_since_reseed: usize,
}

impl Csprng {
    pub fn from_entropy(source: &mut impl EntropySource) -> Result<Self, RandomError> {
        let mut seed = [0; CSPRNG_SEED_BYTES];
        source.fill_seed(&mut seed).map_err(map_entropy_error)?;
        if seed.iter().all(|byte| *byte == 0) {
            return Err(RandomError::EntropyFailure);
        }
        Ok(Self {
            generator: ChaCha20Rng::from_seed(seed),
            bytes_since_reseed: 0,
        })
    }

    /// Fill at most 4 KiB. A failed reseed returns before modifying `output`.
    pub fn try_fill_bytes(
        &mut self,
        source: &mut impl EntropySource,
        output: &mut [u8],
    ) -> Result<(), RandomError> {
        if output.len() > CSPRNG_MAX_REQUEST_BYTES {
            return Err(RandomError::RequestTooLarge);
        }
        if output.is_empty() {
            return Ok(());
        }
        let requested_total = self
            .bytes_since_reseed
            .checked_add(output.len())
            .ok_or(RandomError::RequestTooLarge)?;
        if requested_total > CSPRNG_RESEED_INTERVAL_BYTES {
            let reseeded = Self::from_entropy(source)?;
            self.generator = reseeded.generator;
            self.bytes_since_reseed = 0;
        }
        self.generator.fill_bytes(output);
        self.bytes_since_reseed += output.len();
        Ok(())
    }
}

fn map_entropy_error(error: EntropyError) -> RandomError {
    match error {
        EntropyError::Unavailable => RandomError::EntropyUnavailable,
        EntropyError::Failed => RandomError::EntropyFailure,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestEntropy {
        next_seed: u8,
        fail: bool,
        calls: usize,
    }

    impl TestEntropy {
        fn new() -> Self {
            Self {
                next_seed: 1,
                fail: false,
                calls: 0,
            }
        }
    }

    impl EntropySource for TestEntropy {
        fn fill_seed(&mut self, seed: &mut [u8; CSPRNG_SEED_BYTES]) -> Result<(), EntropyError> {
            self.calls += 1;
            if self.fail {
                return Err(EntropyError::Failed);
            }
            for (index, byte) in seed.iter_mut().enumerate() {
                *byte = self.next_seed.wrapping_add(index as u8);
            }
            self.next_seed = self.next_seed.wrapping_add(1);
            Ok(())
        }
    }

    #[test]
    fn seeded_generators_produce_repeatable_streams() {
        let mut first_source = TestEntropy::new();
        let mut second_source = TestEntropy::new();
        let mut first = Csprng::from_entropy(&mut first_source).unwrap();
        let mut second = Csprng::from_entropy(&mut second_source).unwrap();
        let mut first_output = [0; 64];
        let mut second_output = [0; 64];

        first
            .try_fill_bytes(&mut first_source, &mut first_output)
            .unwrap();
        second
            .try_fill_bytes(&mut second_source, &mut second_output)
            .unwrap();

        assert_eq!(first_output, second_output);
        assert_ne!(first_output, [0; 64]);
    }

    struct UnavailableEntropy;

    impl EntropySource for UnavailableEntropy {
        fn fill_seed(&mut self, _seed: &mut [u8; CSPRNG_SEED_BYTES]) -> Result<(), EntropyError> {
            Err(EntropyError::Unavailable)
        }
    }

    #[test]
    fn unavailable_entropy_fails_initialization_without_fallback() {
        assert_eq!(
            Csprng::from_entropy(&mut UnavailableEntropy).err(),
            Some(RandomError::EntropyUnavailable)
        );
    }

    #[test]
    fn entropy_failure_fails_initialization_without_fallback() {
        let mut source = TestEntropy::new();
        source.fail = true;
        assert_eq!(
            Csprng::from_entropy(&mut source).err(),
            Some(RandomError::EntropyFailure)
        );
        assert_eq!(source.calls, 1);
    }

    #[test]
    fn all_zero_seed_is_rejected_as_an_entropy_failure() {
        struct ZeroEntropy;

        impl EntropySource for ZeroEntropy {
            fn fill_seed(
                &mut self,
                seed: &mut [u8; CSPRNG_SEED_BYTES],
            ) -> Result<(), EntropyError> {
                seed.fill(0);
                Ok(())
            }
        }

        assert_eq!(
            Csprng::from_entropy(&mut ZeroEntropy).err(),
            Some(RandomError::EntropyFailure)
        );
    }

    #[test]
    fn oversized_requests_are_rejected_without_consuming_entropy_or_output() {
        let mut source = TestEntropy::new();
        let mut generator = Csprng::from_entropy(&mut source).unwrap();
        let mut output = [0xa5; CSPRNG_MAX_REQUEST_BYTES + 1];

        assert_eq!(
            generator.try_fill_bytes(&mut source, &mut output),
            Err(RandomError::RequestTooLarge)
        );
        assert_eq!(source.calls, 1);
        assert!(output.iter().all(|byte| *byte == 0xa5));
    }

    #[test]
    fn reseed_failure_does_not_modify_output_or_emit_weak_fallback() {
        let mut source = TestEntropy::new();
        let mut generator = Csprng::from_entropy(&mut source).unwrap();
        let mut chunk = [0; CSPRNG_MAX_REQUEST_BYTES];
        for _ in 0..(CSPRNG_RESEED_INTERVAL_BYTES / CSPRNG_MAX_REQUEST_BYTES) {
            generator.try_fill_bytes(&mut source, &mut chunk).unwrap();
        }

        source.fail = true;
        let mut output = [0xa5; 32];
        assert_eq!(
            generator.try_fill_bytes(&mut source, &mut output),
            Err(RandomError::EntropyFailure)
        );
        assert_eq!(source.calls, 2);
        assert!(output.iter().all(|byte| *byte == 0xa5));
    }
}
