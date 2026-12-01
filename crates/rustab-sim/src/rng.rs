pub const SIM_SEED_ENV: &str = "RUSTAB_SIM_SEED";
pub const SIM_SEEDS_ENV: &str = "RUSTAB_SIM_SEEDS";

struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    const fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
}

#[derive(Debug, Clone)]
pub struct SimRng {
    seed: u64,
    state: [u64; 4],
}

impl SimRng {
    pub fn new(seed: u64) -> Self {
        let mut sm = SplitMix64::new(seed);
        let mut state = [sm.next_u64(), sm.next_u64(), sm.next_u64(), sm.next_u64()];
        if state == [0, 0, 0, 0] {
            state[0] = 1;
        }
        Self { seed, state }
    }

    pub const fn seed(&self) -> u64 {
        self.seed
    }

    pub fn next_u64(&mut self) -> u64 {
        let result = self.state[1].wrapping_mul(5).rotate_left(7).wrapping_mul(9);
        let t = self.state[1] << 17;

        self.state[2] ^= self.state[0];
        self.state[3] ^= self.state[1];
        self.state[1] ^= self.state[2];
        self.state[0] ^= self.state[3];
        self.state[2] ^= t;
        self.state[3] = self.state[3].rotate_left(45);

        result
    }

    pub fn next_u32(&mut self) -> u32 {
        (self.next_u64() >> 32) as u32
    }

    pub fn gen_below_u64(&mut self, upper_exclusive: u64) -> u64 {
        assert!(upper_exclusive > 0, "upper bound must be positive");
        let zone = u64::MAX - (u64::MAX % upper_exclusive);
        loop {
            let value = self.next_u64();
            if value < zone {
                return value % upper_exclusive;
            }
        }
    }

    pub fn gen_range_u64(&mut self, min_inclusive: u64, max_inclusive: u64) -> u64 {
        assert!(min_inclusive <= max_inclusive);
        let span = max_inclusive - min_inclusive;
        if span == u64::MAX {
            return self.next_u64();
        }
        min_inclusive + self.gen_below_u64(span + 1)
    }

    pub fn gen_range_usize(&mut self, min_inclusive: usize, max_inclusive: usize) -> usize {
        assert!(min_inclusive <= max_inclusive);
        let span = (max_inclusive - min_inclusive) as u64;
        min_inclusive + (self.gen_below_u64(span + 1) as usize)
    }

    pub fn gen_range_i64(&mut self, min_inclusive: i64, max_inclusive: i64) -> i64 {
        assert!(min_inclusive <= max_inclusive);
        let span = (max_inclusive as i128 - min_inclusive as i128) as u64;
        if span == u64::MAX {
            return self.next_u64() as i64;
        }
        let offset = self.gen_below_u64(span + 1);
        (min_inclusive as i128 + offset as i128) as i64
    }

    pub fn gen_bool(&mut self, numerator: u32, denominator: u32) -> bool {
        assert!(denominator > 0);
        assert!(numerator <= denominator);
        self.gen_below_u64(denominator as u64) < numerator as u64
    }

    pub fn choose<'a, T>(&mut self, items: &'a [T]) -> Option<&'a T> {
        if items.is_empty() {
            return None;
        }
        let idx = self.gen_below_u64(items.len() as u64) as usize;
        Some(&items[idx])
    }

    pub fn shuffle<T>(&mut self, items: &mut [T]) {
        if items.len() <= 1 {
            return;
        }
        for i in (1..items.len()).rev() {
            let j = self.gen_below_u64((i + 1) as u64) as usize;
            items.swap(i, j);
        }
    }

    pub fn gen_utf8_string(&mut self, max_chars: usize) -> String {
        const ALPHABET: &[char] = &[
            'a', 'Z', '0', '9', ' ', '-', '_', '/', '.', ':', '"', '\\', '{', '}', '[', ']', '\n',
            '\t', '\r', '\x1b', '\x07', 'é', 'ñ', 'Ω', 'ж', '日', '本', '語', '—', '✓', '🦀', '🚀',
            '🎉',
        ];
        let len = self.gen_range_usize(0, max_chars);
        let mut out = String::with_capacity(len * 2);
        for _ in 0..len {
            let ch = *self.choose(ALPHABET).expect("alphabet is non-empty");
            out.push(ch);
        }
        out
    }

    pub fn gen_display_text(&mut self, max_chars: usize) -> String {
        const ALPHABET: &[char] = &[
            'a', 'b', 'c', 'x', 'y', 'Z', '0', '4', '9', ' ', '-', '_', 'é', 'Ω', '日', '語', '—',
            '🦀', '🚀',
        ];
        let len = self.gen_range_usize(1, max_chars.max(1));
        let mut out = String::with_capacity(len * 2);
        for _ in 0..len {
            let ch = *self.choose(ALPHABET).expect("alphabet is non-empty");
            out.push(ch);
        }
        out
    }
}

pub fn sim_seeds(default_count: usize) -> Vec<u64> {
    assert!(default_count > 0, "default seed count must be positive");

    if let Ok(raw) = std::env::var(SIM_SEED_ENV) {
        let seed = raw
            .trim()
            .parse::<u64>()
            .unwrap_or_else(|err| panic!("invalid {SIM_SEED_ENV}={raw:?}: {err}"));
        return vec![seed];
    }

    let count = match std::env::var(SIM_SEEDS_ENV) {
        Ok(raw) => {
            let parsed = raw
                .trim()
                .parse::<usize>()
                .unwrap_or_else(|err| panic!("invalid {SIM_SEEDS_ENV}={raw:?}: {err}"));
            assert!(parsed > 0, "{SIM_SEEDS_ENV} must be positive");
            parsed
        }
        Err(_) => default_count,
    };

    (0..count as u64).collect()
}
