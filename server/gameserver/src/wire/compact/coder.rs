//! Binary arithmetic coding with fixed probabilities. Reading and writing share one description of the format:
//! every call takes the value to write and returns the value that was written or read.

/// One direction of the format: writing, reading, or counting for new tables.
pub trait Coder {
    /// Codes one bit whose probability is entry `context` of the table.
    fn bit(&mut self, context: usize, bit: bool) -> bool;
    /// Codes one bit that is equally likely to be set or not.
    fn even(&mut self, bit: bool) -> bool;
    /// Whether a reader is past the end of its packet, so that what it reads means nothing.
    fn spent(&self) -> bool { false }
    /// Names what follows, for measurements.
    fn mark(&mut self, _field: &'static str) {}

    /// The low `count` bits of `value`, highest first, without a model.
    fn raw(&mut self, count: u32, value: u64) -> u64 {
        (0..count).rev().fold(0, |read, at| read << 1 | u64::from(self.even(value >> at & 1 != 0)))
    }

    /// A value of `count` bits with a probability for every prefix; uses `1 << count` table entries.
    fn tree(&mut self, context: usize, count: u32, value: u32) -> u32 {
        let mut node = 1usize;
        for at in (0..count).rev() {
            node = node << 1 | usize::from(self.bit(context + node, value >> at & 1 != 0));
        }
        node as u32 - (1 << count)
    }

    /// Any unsigned value: its bit length and its two bits after the leading one have probabilities, the rest is
    /// written as it is. Uses `NUMBER` table entries.
    fn number(&mut self, context: usize, value: u64) -> u64 {
        let length = self.tree(context, 6, 64 - (value.leading_zeros()).min(64)).min(63);
        if length < 2 { return u64::from(length); }
        let mut read = 1u64;
        let modelled = (length - 1).min(2);
        let mut node = 1usize;
        for step in 0..modelled {
            let bit = value >> (length - 2 - step) & 1 != 0;
            let bit = if length < 32 { self.bit(context + 64 + 4 * length as usize + node, bit) } else { self.even(bit) };
            node = node << 1 | usize::from(bit);
            read = read << 1 | u64::from(bit);
        }
        let rest = length - 1 - modelled;
        read << rest | self.raw(rest, value & ((1u64 << rest) - 1))
    }

    /// `length` bytes against those of an earlier value: a bit for each that is the same, or the byte itself. The first
    /// `PLACES` bytes have their own entries: 5 from `same` for the bit, by how many before were the same, and 256 from
    /// `other` for the byte.
    fn bytes(&mut self, same: usize, other: usize, before: Option<&[u8]>, now: &[u8], length: usize) -> Vec<u8> {
        let (mut out, mut run) = (Vec::with_capacity(length), 0usize);
        for at in 0..length {
            let byte = now.get(at).copied().unwrap_or(0);
            let place = at.min(PLACES - 1);
            if let Some(guess) = before.and_then(|before| before.get(at).copied()) {
                if self.bit(same + place * 5 + run, byte == guess) { run = (run + 1).min(4); out.push(guess); continue; }
                run = 0;
            }
            out.push(self.tree(other + place * 256, 8, u32::from(byte)) as u8);
        }
        out
    }

    /// A signed value, as `number` of its ZigZag form.
    fn signed(&mut self, context: usize, value: i64) -> i64 {
        let coded = self.number(context, (value << 1 ^ value >> 63) as u64);
        (coded >> 1) as i64 ^ -((coded & 1) as i64)
    }
}

/// How many bytes of `bytes` have their own table entries.
pub const PLACES: usize = 48;

/// Table entries one `number` or `signed` uses.
pub const NUMBER: usize = 192;

/// Probabilities are out of 65536 and never certain.
const SCALE: u32 = 16;

fn split(low: u32, high: u32, probability: u32) -> u32 {
    let range = high - low;
    low + ((u64::from(range) * u64::from(probability)) >> SCALE) as u32
}

pub struct Writer<'a> {
    table: &'a [u16],
    low: u32,
    high: u32,
    out: Vec<u8>,
}

impl<'a> Writer<'a> {
    pub fn new(table: &'a [u16]) -> Self { Self { table, low: 0, high: u32::MAX, out: Vec::with_capacity(512) } }

    fn code(&mut self, probability: u32, bit: bool) -> bool {
        let middle = split(self.low, self.high, probability);
        if bit { self.high = middle } else { self.low = middle + 1 }
        while (self.low ^ self.high) & 0xff00_0000 == 0 {
            self.out.push((self.high >> 24) as u8);
            self.low <<= 8;
            self.high = self.high << 8 | 0xff;
        }
        bit
    }

    /// Bytes this would take if it ended now, within one.
    pub fn len(&self) -> usize { self.out.len() + 1 }

    /// The shortest ending: the reader continues with zero bytes past the end.
    pub fn finish(mut self) -> Vec<u8> {
        for kept in 0..=4u32 {
            let mask = if kept == 0 { 0 } else { u32::MAX << (32 - 8 * kept) };
            let value = if self.low & !mask == 0 { Some(self.low) } else { (self.low & mask).checked_add((!mask).wrapping_add(1)).filter(|_| kept != 0) };
            if let Some(value) = value.filter(|value| *value >= self.low && *value <= self.high) {
                self.out.extend_from_slice(&value.to_be_bytes()[..kept as usize]);
                break;
            }
        }
        self.out
    }
}

impl Coder for Writer<'_> {
    fn bit(&mut self, context: usize, bit: bool) -> bool {
        #[cfg(test)]
        counted::note(context, bit, self.table[context]);
        self.code(u32::from(self.table[context]), bit)
    }
    fn even(&mut self, bit: bool) -> bool {
        #[cfg(test)]
        counted::cost(1.);
        self.code(1 << (SCALE - 1), bit)
    }
    #[cfg(test)]
    fn mark(&mut self, field: &'static str) { counted::mark(field); }
}

pub struct Reader<'a> {
    table: &'a [u16],
    low: u32,
    high: u32,
    value: u32,
    input: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    pub fn new(table: &'a [u16], input: &'a [u8]) -> Self {
        let mut reader = Self { table, low: 0, high: u32::MAX, value: 0, input, at: 0 };
        for _ in 0..4 { reader.shift(); }
        reader
    }

    fn shift(&mut self) {
        self.value = self.value << 8 | u32::from(self.input.get(self.at).copied().unwrap_or(0));
        self.at += 1;
    }

    /// Whether reading stopped where a writer would have. A packet read against the wrong records rarely does.
    pub fn complete(&self) -> bool { self.at >= self.input.len() && self.at <= self.input.len() + 4 }

    fn code(&mut self, probability: u32) -> bool {
        let middle = split(self.low, self.high, probability);
        let bit = self.value <= middle;
        if bit { self.high = middle } else { self.low = middle + 1 }
        while (self.low ^ self.high) & 0xff00_0000 == 0 {
            self.low <<= 8;
            self.high = self.high << 8 | 0xff;
            self.shift();
        }
        bit
    }
}

impl Coder for Reader<'_> {
    fn bit(&mut self, context: usize, _: bool) -> bool { self.code(u32::from(self.table[context])) }
    fn even(&mut self, _: bool) -> bool { self.code(1 << (SCALE - 1)) }
    fn spent(&self) -> bool { self.at > self.input.len() + 4 }
}

/// Counts what every `Writer` of this thread writes, to make a table from recorded matches.
#[cfg(test)]
pub mod counted {
    use std::cell::RefCell;
    use std::collections::BTreeMap;

    thread_local!(static COUNTS: RefCell<Option<Vec<[u32; 2]>>> = const { RefCell::new(None) });

    pub fn start(size: usize) { COUNTS.set(Some(vec![[0; 2]; size])); }
    pub fn take() -> Vec<[u32; 2]> { COUNTS.take().unwrap_or_default() }
    pub(super) fn note(context: usize, bit: bool, probability: u16) {
        COUNTS.with_borrow_mut(|counts| if let Some(counts) = counts { counts[context][usize::from(bit)] += 1; });
        let set = f64::from(probability) / 65536.;
        cost(-if bit { set } else { 1. - set }.log2());
    }

    // The bits each kind of field took.
    thread_local!(static COSTS: RefCell<(&'static str, BTreeMap<&'static str, f64>)> = const { RefCell::new(("", BTreeMap::new())) });

    pub(super) fn mark(field: &'static str) { COSTS.with_borrow_mut(|costs| costs.0 = field); }
    pub(super) fn cost(bits: f64) { COSTS.with_borrow_mut(|costs| *costs.1.entry(costs.0).or_default() += bits); }
    pub fn costs() -> BTreeMap<&'static str, f64> { COSTS.take().1 }

    pub fn table(counts: &[[u32; 2]]) -> Vec<u16> {
        counts.iter().map(|[clear, set]| {
            let (clear, set) = (f64::from(*clear) + 0.4, f64::from(*set) + 0.4);
            (65536. * set / (clear + set)).round().clamp(32., 65504.) as u16
        }).collect()
    }
}

/// Writes the same values in whole bytes, for connections with the compact format switched off.
#[derive(Default)]
pub struct PlainWriter { out: Vec<u8> }

impl PlainWriter {
    pub fn len(&self) -> usize { self.out.len() }
    pub fn finish(self) -> Vec<u8> { self.out }
}

impl Coder for PlainWriter {
    fn bit(&mut self, _: usize, bit: bool) -> bool { self.even(bit) }
    fn even(&mut self, bit: bool) -> bool { self.out.push(u8::from(bit)); bit }
    fn raw(&mut self, count: u32, value: u64) -> u64 {
        self.out.extend_from_slice(&value.to_le_bytes()[..count.div_ceil(8) as usize]);
        value
    }
    fn tree(&mut self, _: usize, count: u32, value: u32) -> u32 { self.raw(count, u64::from(value)) as u32 }
    fn number(&mut self, _: usize, value: u64) -> u64 {
        let mut rest = value;
        while rest > 0x7f { self.out.push(rest as u8 | 0x80); rest >>= 7; }
        self.out.push(rest as u8);
        value
    }
    fn bytes(&mut self, _: usize, _: usize, _: Option<&[u8]>, now: &[u8], _: usize) -> Vec<u8> {
        self.out.extend_from_slice(now);
        now.to_vec()
    }
}

pub struct PlainReader<'a> { input: &'a [u8], at: usize }

impl<'a> PlainReader<'a> {
    pub fn new(input: &'a [u8]) -> Self { Self { input, at: 0 } }
    pub fn complete(&self) -> bool { self.at == self.input.len() }
    fn byte(&mut self) -> u8 {
        let byte = self.input.get(self.at).copied().unwrap_or(0);
        self.at += 1;
        byte
    }
}

impl Coder for PlainReader<'_> {
    fn bit(&mut self, _: usize, _: bool) -> bool { self.byte() != 0 }
    fn even(&mut self, _: bool) -> bool { self.byte() != 0 }
    fn spent(&self) -> bool { self.at > self.input.len() }
    fn raw(&mut self, count: u32, _: u64) -> u64 {
        let value = (0..count.div_ceil(8)).fold(0, |value, at| value | u64::from(self.byte()) << (8 * at));
        if count < 64 { value & ((1 << count) - 1) } else { value }
    }
    fn tree(&mut self, _: usize, count: u32, _: u32) -> u32 { self.raw(count, 0) as u32 }
    fn number(&mut self, _: usize, _: u64) -> u64 {
        let mut value = 0u64;
        for shift in (0..64).step_by(7) {
            let byte = self.byte();
            value |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 { break; }
        }
        value
    }
    fn bytes(&mut self, _: usize, _: usize, _: Option<&[u8]>, _: &[u8], length: usize) -> Vec<u8> { (0..length).map(|_| self.byte()).collect() }
}
