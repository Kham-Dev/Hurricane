//! Maps by numbers of our own or addresses, looked at for every draw: nobody picks such keys to make them collide, so they need no more than
//! a multiplication. (The standard library's way took 3 % of the recording threads.)
use std::hash::{BuildHasherDefault, Hasher};

pub(crate) type Map<K, V> = std::collections::HashMap<K, V, BuildHasherDefault<Sum>>;

#[derive(Clone, Copy)]
pub(crate) struct Sum(u64);

impl Default for Sum {
    #[inline]
    fn default() -> Sum {
        Sum(0x243f_6a88_85a3_08d3)
    }
}

impl Sum {
    /// Both halves of the product count: the low one alone leaves the low bits of an address on 256 bytes empty, which the maps take their
    /// places from.
    #[inline]
    fn add(&mut self, word: u64) {
        let product = u128::from(self.0 ^ word) * 0x9e37_79b9_7f4a_7c15;
        self.0 = product as u64 ^ (product >> 64) as u64;
    }
}

impl Hasher for Sum {
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let (words, rest) = bytes.as_chunks::<8>();
        words.iter().for_each(|w| self.add(u64::from_le_bytes(*w)));
        let n = rest.len();
        if n != 0 {
            let word = if n >= 4 {
                let lo = u32::from_le_bytes([rest[0], rest[1], rest[2], rest[3]]);
                let hi = u32::from_le_bytes([rest[n - 4], rest[n - 3], rest[n - 2], rest[n - 1]]);
                u64::from(lo) | (u64::from(hi) << ((n - 4) * 8))
            } else {
                u64::from(rest[0])
                    | (u64::from(rest[n >> 1]) << ((n >> 1) * 8))
                    | (u64::from(rest[n - 1]) << ((n - 1) * 8))
            };
            self.add(word);
        }
    }
    #[inline]
    fn write_u8(&mut self, n: u8) {
        self.add(n.into());
    }
    #[inline]
    fn write_u16(&mut self, n: u16) {
        self.add(n.into());
    }
    #[inline]
    fn write_u32(&mut self, n: u32) {
        self.add(n.into());
    }
    #[inline]
    fn write_u64(&mut self, n: u64) {
        self.add(n);
    }
    #[inline]
    fn write_u128(&mut self, n: u128) {
        self.add(n as u64);
        self.add((n >> 64) as u64);
    }
    #[inline]
    fn write_usize(&mut self, n: usize) {
        self.add(n as u64);
    }
    #[inline]
    fn write_i8(&mut self, n: i8) {
        self.add((n as u8).into());
    }
    #[inline]
    fn write_i16(&mut self, n: i16) {
        self.add((n as u16).into());
    }
    #[inline]
    fn write_i32(&mut self, n: i32) {
        self.add((n as u32).into());
    }
    #[inline]
    fn write_i64(&mut self, n: i64) {
        self.add(n as u64);
    }
    #[inline]
    fn write_i128(&mut self, n: i128) {
        self.write_u128(n as u128);
    }
    #[inline]
    fn write_isize(&mut self, n: isize) {
        self.add(n as usize as u64);
    }
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::hash::{BuildHasher, Hash};

    fn sum(key: impl Hash) -> u64 {
        BuildHasherDefault::<Sum>::default().hash_one(key)
    }

    /// How many of 4,096 places 4,096 keys come to, by the low bits: about 63 % of them where the places are as good as thrown.
    fn spread(key: impl Fn(u64) -> u64) -> usize {
        (0..4096).map(|i| key(i) & 4095).collect::<std::collections::HashSet<_>>().len()
    }

    #[test]
    fn keys_a_step_apart_come_to_different_places() {
        for step in [1, 16, 32, 256, 0x1_0000, 0x20_0000] {
            let n = spread(|i| sum(0x1_6800_0000 + i * step));
            assert!(n > 2300, "{n} places for addresses {step} apart");
            let n = spread(|i| sum((0x1_6800_0000 + i * step, 256u32)));
            assert!(n > 2300, "{n} places for pairs {step} apart");
        }
        let mut map = Map::default();
        for i in 0..1000u64 {
            map.insert(Box::<[u32]>::from([i as u32, 7, 9]), i);
        }
        assert!((0..1000u64).all(|i| map.get(&[i as u32, 7, 9][..]) == Some(&i)));
        assert_ne!(sum(&[1u8, 2, 3][..]), sum(&[1u8, 2, 3, 0][..]));
    }
}
