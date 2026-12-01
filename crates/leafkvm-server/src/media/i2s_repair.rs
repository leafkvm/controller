// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! Repair of the HDMI receiver's I2S data line after digital silence.
//!
//! After the line has idled low, its first rising edge arrives late: the
//! capture reads the first 1 to 5 one-bits of the next word as zeros, more of
//! them the longer the silence was. A sample of -1 (0xFFFF) then arrives as
//! 0x7FFF down to 0x03FF, a one-sample spike of up to full scale that is
//! heard as a pop. Sounds that fade into digital silence hit this repeatedly.
//!
//! Only the first non-zero word after a run of zero words can be affected.
//! The repair restores the lost bits of such a word when it looks damaged: a
//! positive value whose highest bits are ones, followed by a much smaller
//! sample on the same channel. A real sound that starts at full level is left
//! alone, because the next sample is just as large. A word that lost all of
//! its one-bits reads as zero and stays silent.

/// Zero words (both channels counted) needed before a word can be damaged.
/// Damage has been measured from about 12 zero words upwards.
const MIN_ZERO_WORDS: usize = 8;
/// The smallest damaged value that matters; below this there is no audible
/// spike to remove.
const MIN_VALUE: i16 = 0x100;
/// A value with more leading zeros than this is not a damaged small negative.
const MAX_LEADING_ZEROS: u32 = 7;
/// One-bits required directly below the leading zeros.
const MIN_LEADING_ONES: u32 = 2;
/// How much smaller the next sample must be for this word to be a spike.
const SPIKE_RATIO: u32 = 4;

/// Streaming repair state; keep one per capture session.
#[derive(Default)]
pub struct SilenceEdgeRepair {
    zero_words: usize,
}

impl SilenceEdgeRepair {
    /// Repair interleaved samples in place and return how many words changed.
    pub fn process(&mut self, samples: &mut [i16], channels: usize) -> usize {
        let mut repaired = 0;
        for i in 0..samples.len() {
            let word = samples[i];
            if word == 0 {
                self.zero_words += 1;
                continue;
            }
            if self.zero_words >= MIN_ZERO_WORDS {
                let next = samples.get(i + channels).copied().unwrap_or(0);
                if let Some(fixed) = restore(word, next) {
                    samples[i] = fixed;
                    repaired += 1;
                }
            }
            self.zero_words = 0;
        }
        repaired
    }
}

/// The original value of `word` if it is a damaged word followed by `next`.
fn restore(word: i16, next: i16) -> Option<i16> {
    if word < MIN_VALUE {
        return None;
    }
    let bits = word as u16;
    let zeros = bits.leading_zeros();
    let ones = (bits << zeros).leading_ones();
    let spike = u32::from(next.unsigned_abs()) * SPIKE_RATIO < u32::from(bits);
    (zeros <= MAX_LEADING_ZEROS && ones >= MIN_LEADING_ONES && spike)
        .then(|| (bits | !(u16::MAX >> zeros)) as i16)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Twelve silent frames, then `words`, as stereo with a silent right.
    fn after_silence(words: &[i16]) -> Vec<i16> {
        let mut samples = vec![0; 24];
        for &word in words {
            samples.extend([word, 0]);
        }
        samples
    }

    fn repair(mut samples: Vec<i16>) -> Vec<i16> {
        SilenceEdgeRepair::default().process(&mut samples, 2);
        samples
    }

    #[test]
    fn repairs_damaged_edges_after_silence() {
        for damaged in [0x7FFF, 0x3FFF, 0x1FFF, 0x0FFF, 0x07FF, 0x03FF] {
            assert_eq!(
                repair(after_silence(&[damaged, -1]))[24],
                -1,
                "{damaged:#x}"
            );
        }
        assert_eq!(repair(after_silence(&[0x0FFE, -2]))[24], -2);
        assert_eq!(repair(after_silence(&[0x07F0, -16]))[24], -16);
        assert_eq!(repair(after_silence(&[0x0F00, -256]))[24], -256);

        // Right channel.
        let mut right = vec![0; 24];
        right.extend([0, 0x07FF, 0, -1]);
        assert_eq!(repair(right)[25], -1);

        // Silence carries across buffers.
        let mut state = SilenceEdgeRepair::default();
        state.process(&mut [0; 24], 2);
        let mut samples = [0x7FFF, 0, -1, 0];
        assert_eq!(state.process(&mut samples, 2), 1);
        assert_eq!(samples[0], -1);
    }

    #[test]
    fn leaves_valid_audio_untouched() {
        for word in [0x7FFF, 0x4000, 0x1FFF] {
            let samples = after_silence(&[word, word]);
            assert_eq!(repair(samples.clone()), samples, "{word:#x}");
        }
        for word in [1, 2, 0x00FF, -1, -300, i16::MIN] {
            let samples = after_silence(&[word, 0]);
            assert_eq!(repair(samples.clone()), samples, "{word}");
        }
        let no_silence = vec![100, 0, 0x7FFF, 0, 0, 0, -1, 0];
        assert_eq!(repair(no_silence.clone()), no_silence);
    }
}
