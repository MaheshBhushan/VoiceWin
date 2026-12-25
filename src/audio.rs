//! Sample arithmetic for 16 kHz mono 16-bit PCM.

pub const SAMPLE_RATE: u32 = 16_000;
pub const BYTES_PER_MS: usize = 32;

fn samples(pcm: &[u8]) -> impl ExactSizeIterator<Item = i16> {
    pcm.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]]))
}

/// Mean amplitude scaled so that normal speech lands between 0 and 1.
pub fn level(pcm: &[u8]) -> f32 {
    let samples = samples(pcm);
    let count = samples.len();
    if count == 0 {
        return 0.0;
    }
    let sum: u64 = samples.map(|s| u64::from(s.unsigned_abs())).sum();
    (sum as f32 / count as f32 / 2000.0).min(1.0)
}

pub fn peak(pcm: &[u8]) -> u16 {
    samples(pcm).map(i16::unsigned_abs).max().unwrap_or(0)
}

pub const WAV_HEADER: usize = 44;

/// Fills in the header of a buffer that starts with `WAV_HEADER` spare bytes.
pub fn write_wav_header(wav: &mut [u8]) {
    let data = (wav.len() - WAV_HEADER) as u32;
    let mut header = [0u8; WAV_HEADER];
    header[0..4].copy_from_slice(b"RIFF");
    header[4..8].copy_from_slice(&(36 + data).to_le_bytes());
    header[8..16].copy_from_slice(b"WAVEfmt ");
    header[16..20].copy_from_slice(&16u32.to_le_bytes());
    header[20..22].copy_from_slice(&1u16.to_le_bytes()); // PCM
    header[22..24].copy_from_slice(&1u16.to_le_bytes()); // mono
    header[24..28].copy_from_slice(&SAMPLE_RATE.to_le_bytes());
    header[28..32].copy_from_slice(&(SAMPLE_RATE * 2).to_le_bytes());
    header[32..34].copy_from_slice(&2u16.to_le_bytes());
    header[34..36].copy_from_slice(&16u16.to_le_bytes());
    header[36..40].copy_from_slice(b"data");
    header[40..44].copy_from_slice(&data.to_le_bytes());
    wav[..WAV_HEADER].copy_from_slice(&header);
}

#[cfg(test)]
mod tests {
    use super::*;
    use tear_pbt::prelude::*;

    #[test]
    fn measures_extreme_samples_without_overflow() {
        let pcm = i16::MIN.to_le_bytes().repeat(100);
        assert_eq!(level(&pcm), 1.0);
        assert_eq!(peak(&pcm), 32768);
        assert_eq!(level(&[]), 0.0);
    }

    #[tear_pbt::test]
    fn the_wav_header_describes_the_samples() {
        property(gens::vec(gens::i16_range(i16::MIN..=i16::MAX), 0..=50), |_, samples| {
            let pcm: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
            let mut wav = vec![0; WAV_HEADER];
            wav.extend_from_slice(&pcm);
            write_wav_header(&mut wav);
            let field = |at: usize| u32::from_le_bytes(wav[at..at + 4].try_into().unwrap()) as usize;
            prop_assert_eq!((field(4), field(40)), (wav.len() - 8, pcm.len()));
            prop_assert_eq!(&wav[WAV_HEADER..], &pcm[..]);
            prop_assert!((0.0..=1.0).contains(&level(&pcm)));
            prop_assert_eq!(
                usize::from(peak(&pcm)),
                samples.iter().map(|s| s.unsigned_abs().into()).max().unwrap_or(0)
            );
        })
        .check();
    }
}
