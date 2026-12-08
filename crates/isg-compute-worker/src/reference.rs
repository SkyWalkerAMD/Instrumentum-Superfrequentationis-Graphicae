use isg_protocol::v04::StressWorkload;

fn input_word(seed: u32, index: u32) -> u32 {
    // For a fixed seed, odd multipliers and reversible xor-shifts preserve
    // distinct words at every distinct 32-bit address.
    let key = seed.rotate_left(11) ^ 0xd68b_74a3;
    let word = index.wrapping_mul(0x7f4a_7c15).wrapping_add(key);
    let word = (word ^ (word >> 15)).wrapping_mul(0x93d7_65bd);
    word ^ (word >> 16)
}

pub(crate) fn fill_input(seed: u32, first: u32, values: &mut [u32]) {
    for (offset, value) in values.iter_mut().enumerate() {
        *value = input_word(seed, first.wrapping_add(offset as u32));
    }
}

pub(crate) fn error_count(workload: StressWorkload, seed: u32, first: u32, actual: &[u32]) -> u64 {
    let mut errors = 0;
    for source in 0..actual.len() {
        let word = input_word(seed, first.wrapping_add(source as u32));
        let matches = match workload {
            StressWorkload::Vram => actual[source] == u32::MAX - word,
            StressWorkload::Interconnect => {
                // Follow each source to its destination, wrapping within this
                // dispatch. Undo the destination's addition to recover the input.
                let destination = if source == 0 {
                    actual.len() - 1
                } else {
                    source - 1
                };
                let bias = (destination as u32) ^ 0x85eb_ca6b;
                actual[destination].wrapping_sub(bias) == word
            }
        };
        errors += u64::from(!matches);
    }
    errors
}

#[cfg(test)]
mod tests {
    use super::*;
    use StressWorkload::{Interconnect, Vram};

    const SEED: u32 = 0xffff_fffd;
    const FIRST: u32 = 0xffff_fffe;
    const INPUT: [u32; 5] = [
        0x0b09_ac10,
        0xac89_408e,
        0x04d0_5771,
        0x19b6_bda5,
        0x3a82_1483,
    ];
    const VRAM: [u32; 5] = [
        0xf4f6_53ef,
        0x5376_bf71,
        0xfb2f_a88e,
        0xe649_425a,
        0xc57d_eb7c,
    ];
    const INTERCONNECT: [u32; 5] = [
        0x3275_0af9,
        0x8abc_21db,
        0x9fa2_880e,
        0xc06d_deeb,
        0x90f5_767f,
    ];

    #[test]
    fn input_words_follow_the_global_index_across_batches_and_wrap() {
        let mut input = [0; 5];
        fill_input(SEED, FIRST, &mut input);
        assert_eq!(input, INPUT);
        let mut split = [0; 5];
        fill_input(SEED, FIRST, &mut split[..2]);
        fill_input(SEED, 0, &mut split[2..]);
        assert_eq!(split, INPUT);
    }

    #[test]
    fn fixed_readbacks_count_damaged_words_at_every_position() {
        for (workload, golden) in [(Vram, VRAM), (Interconnect, INTERCONNECT)] {
            assert_eq!(error_count(workload, SEED, FIRST, &golden), 0);
            for index in 0..golden.len() {
                let mut damaged = golden;
                damaged[index] ^= 1 << (index * 7);
                assert_eq!(error_count(workload, SEED, FIRST, &damaged), 1);
            }
            let mut damaged = golden;
            damaged[0] ^= u32::MAX;
            damaged[4] ^= 1;
            assert_eq!(error_count(workload, SEED, FIRST, &damaged), 2);
            let all_damaged = golden.map(|word| word ^ u32::MAX);
            assert_eq!(error_count(workload, SEED, FIRST, &all_damaged), 5);
        }
    }

    #[test]
    fn empty_and_single_word_batches() {
        let seed = 0x1357_9bdf;
        let first = 0x2468_ace0;
        let mut input = [0];
        fill_input(seed, first, &mut []);
        fill_input(seed, first, &mut input);
        assert_eq!(input, [0x8cc3_6226]);
        for (workload, word) in [(Vram, 0x733c_9dd9), (Interconnect, 0x12af_2c91)] {
            assert_eq!(error_count(workload, seed, first, &[]), 0);
            assert_eq!(error_count(workload, seed, first, &[word]), 0);
            assert_eq!(error_count(workload, seed, first, &[word ^ 1]), 1);
        }
    }

    #[test]
    fn partial_workgroup_and_separate_dispatch_boundaries() {
        let seed = u32::MAX;
        let first = 0xffff_ffe0;
        let mut input = [0; 67];
        fill_input(seed, first, &mut input);
        let vram = input.map(|word| !word);
        assert_eq!(
            [vram[63], vram[64], vram[66]],
            [0x41d9_4c1d, 0x2bcc_8a68, 0x5175_3431]
        );
        assert_eq!(error_count(Vram, seed, first, &vram), 0);

        let mut readback: [u32; 67] = std::array::from_fn(|i| {
            input[(i + 1) % input.len()].wrapping_add(i as u32 ^ 0x85eb_ca6b)
        });
        assert_eq!(
            [readback[63], readback[64], readback[66]],
            [0x5a1f_3feb, 0x9b3d_f9b9, 0xf945_22f0]
        );
        assert_eq!(error_count(Interconnect, seed, first, &readback), 0);

        // Splitting the same work into 64 and 3 changes the first batch's
        // wraparound and restarts the destination indices in the second batch.
        assert_eq!(error_count(Interconnect, seed, first, &readback[..64]), 1);
        assert_eq!(error_count(Interconnect, seed, 32, &readback[64..]), 3);
        readback[63] = 0xf945_231b;
        readback[64..].copy_from_slice(&[0x9b3d_f9f9, 0x3476_9638, 0x5a1f_4000]);
        assert_eq!(error_count(Interconnect, seed, first, &readback[..64]), 0);
        assert_eq!(error_count(Interconnect, seed, 32, &readback[64..]), 0);
    }
}
