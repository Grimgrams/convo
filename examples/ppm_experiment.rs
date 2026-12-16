//! PPM (Prediction by Partial Matching) experiment.
//!
//! Implements the classic PPM-C model (Cleary & Witten, "Data Compression
//! Using Adaptive Coding and Partial String Matching", 1984) with a 32-bit
//! arithmetic coder, then benchmarks it against brotli-11 and zstd-19 on real
//! convo archives.
//!
//! Run with: cargo run --release --example ppm_experiment

use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};

// --- Arithmetic coder ---

const HALF: u64 = 1 << 31;
const QUARTER: u64 = 1 << 30;
const THREE_QUARTERS: u64 = 3 << 30;
const TOP: u64 = 1 << 32;
const MASK: u64 = TOP - 1;

struct BitWriter {
    bytes: Vec<u8>,
    current: u8,
    bits: u8,
}

impl BitWriter {
    fn new() -> Self {
        Self { bytes: Vec::new(), current: 0, bits: 0 }
    }

    fn write_bit(&mut self, bit: bool) {
        self.current = (self.current << 1) | u8::from(bit);
        self.bits += 1;
        if self.bits == 8 {
            self.bytes.push(self.current);
            self.current = 0;
            self.bits = 0;
        }
    }

    fn finish(mut self) -> Vec<u8> {
        if self.bits > 0 {
            self.current <<= 8 - self.bits;
            self.bytes.push(self.current);
        }
        self.bytes
    }
}

struct BitReader<'a> {
    bytes: &'a [u8],
    position: usize,
    current: u8,
    bits_left: u8,
}

impl<'a> BitReader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, position: 0, current: 0, bits_left: 0 }
    }

    fn read_bit(&mut self) -> bool {
        if self.bits_left == 0 {
            self.current = self.bytes.get(self.position).copied().unwrap_or(0);
            self.position += 1;
            self.bits_left = 8;
        }
        let bit = (self.current >> (self.bits_left - 1)) & 1 == 1;
        self.bits_left -= 1;
        bit
    }
}

struct ArithmeticEncoder {
    low: u64,
    high: u64,
    pending: usize,
    writer: BitWriter,
}

impl ArithmeticEncoder {
    fn new() -> Self {
        Self { low: 0, high: MASK, pending: 0, writer: BitWriter::new() }
    }

    fn encode(&mut self, cum: u64, freq: u64, total: u64) {
        let range = self.high - self.low + 1;
        self.high = self.low + range * (cum + freq) / total - 1;
        self.low += range * cum / total;

        loop {
            if self.high < HALF {
                self.emit(false);
            } else if self.low >= HALF {
                self.emit(true);
                self.low -= HALF;
                self.high -= HALF;
            } else if self.low >= QUARTER && self.high < THREE_QUARTERS {
                self.pending += 1;
                self.low -= QUARTER;
                self.high -= QUARTER;
            } else {
                break;
            }
            self.low = (self.low << 1) & MASK;
            self.high = ((self.high << 1) | 1) & MASK;
        }
    }

    fn emit(&mut self, bit: bool) {
        self.writer.write_bit(bit);
        let inverse = !bit;
        for _ in 0..self.pending {
            self.writer.write_bit(inverse);
        }
        self.pending = 0;
    }

    fn finish(mut self) -> Vec<u8> {
        self.pending += 1;
        if self.low < QUARTER {
            self.emit(false);
        } else {
            self.emit(true);
        }
        self.writer.finish()
    }
}

struct ArithmeticDecoder<'a> {
    low: u64,
    high: u64,
    code: u64,
    reader: BitReader<'a>,
}

impl<'a> ArithmeticDecoder<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        let mut reader = BitReader::new(bytes);
        let mut code = 0u64;
        for _ in 0..32 {
            code = (code << 1) | u64::from(reader.read_bit());
        }
        Self { low: 0, high: MASK, code, reader }
    }

    fn target(&self, total: u64) -> u64 {
        let range = self.high - self.low + 1;
        (((self.code - self.low + 1) * total - 1) / range).min(total - 1)
    }

    fn decode(&mut self, cum: u64, freq: u64, total: u64) {
        let range = self.high - self.low + 1;
        self.high = self.low + range * (cum + freq) / total - 1;
        self.low += range * cum / total;

        loop {
            if self.high < HALF {
                // nothing to subtract
            } else if self.low >= HALF {
                self.code -= HALF;
                self.low -= HALF;
                self.high -= HALF;
            } else if self.low >= QUARTER && self.high < THREE_QUARTERS {
                self.code -= QUARTER;
                self.low -= QUARTER;
                self.high -= QUARTER;
            } else {
                break;
            }
            self.low = (self.low << 1) & MASK;
            self.high = ((self.high << 1) | 1) & MASK;
            let bit = self.reader.read_bit();
            self.code = ((self.code << 1) & MASK) | u64::from(bit);
        }
    }
}

// --- PPM model ---

#[derive(Default)]
struct Stats {
    /// (symbol, count), kept sorted by symbol for deterministic cumulative sums.
    counts: Vec<(u8, u32)>,
    total: u32,
}

impl Stats {
    fn count(&self, symbol: u8) -> Option<u32> {
        self.counts
            .iter()
            .find(|(s, _)| *s == symbol)
            .map(|(_, c)| *c)
    }

    /// PPM-C escape estimate: the number of distinct symbols seen.
    fn escape(&self) -> u32 {
        (self.counts.len() as u32).max(1)
    }

    fn cum_below(&self, symbol: u8) -> u32 {
        self.counts
            .iter()
            .take_while(|(s, _)| *s < symbol)
            .map(|(_, c)| *c)
            .sum()
    }

    fn add(&mut self, symbol: u8) {
        match self.counts.iter_mut().find(|(s, _)| *s == symbol) {
            Some((_, count)) => *count += 1,
            None => {
                self.counts.push((symbol, 1));
                self.counts.sort_by_key(|(s, _)| *s);
            }
        }
        self.total += 1;
        if self.total >= 8192 {
            // Rescale to keep the frequencies bounded.
            for (_, count) in &mut self.counts {
                *count = (*count + 1) / 2;
            }
            self.total = self.counts.iter().map(|(_, c)| *c).sum();
        }
    }
}

struct Ppm {
    max_order: usize,
    contexts: HashMap<Vec<u8>, Stats>,
    history: Vec<u8>,
}

impl Ppm {
    fn new(max_order: usize) -> Self {
        Self { max_order, contexts: HashMap::new(), history: Vec::new() }
    }

    fn encode_symbol(&mut self, encoder: &mut ArithmeticEncoder, symbol: u8) {
        let mut order = self.max_order.min(self.history.len());
        loop {
            let context = self.history[self.history.len() - order..].to_vec();
            if let Some(stats) = self.contexts.get(&context) {
                let escape = stats.escape();
                let total = u64::from(stats.total) + u64::from(escape);
                match stats.count(symbol) {
                    Some(count) => {
                        encoder.encode(u64::from(stats.cum_below(symbol)), u64::from(count), total);
                        break;
                    }
                    None => encoder.encode(u64::from(stats.total), u64::from(escape), total),
                }
            }
            if order == 0 {
                // Order -1: uniform over all byte values.
                encoder.encode(u64::from(symbol), 1, 256);
                break;
            }
            order -= 1;
        }
        self.update(symbol);
    }

    fn decode_symbol(&mut self, decoder: &mut ArithmeticDecoder) -> u8 {
        let mut order = self.max_order.min(self.history.len());
        let symbol = loop {
            let context = self.history[self.history.len() - order..].to_vec();
            if let Some(stats) = self.contexts.get(&context) {
                let escape = stats.escape();
                let total = u64::from(stats.total) + u64::from(escape);
                let target = decoder.target(total);
                let mut cum = 0u64;
                let mut decided = None;
                for (s, count) in &stats.counts {
                    if target < cum + u64::from(*count) {
                        decided = Some((*s, cum, u64::from(*count)));
                        break;
                    }
                    cum += u64::from(*count);
                }
                match decided {
                    Some((s, cum, count)) => {
                        decoder.decode(cum, count, total);
                        break s;
                    }
                    None => decoder.decode(u64::from(stats.total), u64::from(escape), total),
                }
            }
            if order == 0 {
                let target = decoder.target(256);
                decoder.decode(target, 1, 256);
                break target as u8;
            }
            order -= 1;
        };
        self.update(symbol);
        symbol
    }

    fn update(&mut self, symbol: u8) {
        for order in 0..=self.max_order.min(self.history.len()) {
            let context = self.history[self.history.len() - order..].to_vec();
            self.contexts.entry(context).or_default().add(symbol);
        }
        self.history.push(symbol);
        if self.history.len() > self.max_order {
            self.history.remove(0);
        }
    }
}

fn ppm_compress(data: &[u8], max_order: usize) -> Vec<u8> {
    let mut encoder = ArithmeticEncoder::new();
    let mut model = Ppm::new(max_order);
    for &byte in data {
        model.encode_symbol(&mut encoder, byte);
    }
    encoder.finish()
}

fn ppm_decompress(data: &[u8], max_order: usize, output_len: usize) -> Vec<u8> {
    let mut decoder = ArithmeticDecoder::new(data);
    let mut model = Ppm::new(max_order);
    (0..output_len)
        .map(|_| model.decode_symbol(&mut decoder))
        .collect()
}

// --- Benchmark ---

fn gunzip(path: &str) -> Vec<u8> {
    let compressed = fs::read(path).expect("read archive");
    let mut decoder = flate2::read::GzDecoder::new(&compressed[..]).expect("gzip header");
    let mut raw = Vec::new();
    decoder.read_to_end(&mut raw).expect("gunzip");
    raw
}

fn brotli_compress(data: &[u8]) -> Vec<u8> {
    let mut writer = brotli::CompressorWriter::new(Vec::new(), 4096, 11, 22);
    writer.write_all(data).unwrap();
    writer.flush().unwrap();
    writer.into_inner()
}

fn main() {
    let archives = [
        "/Users/grimgram/.convo/conversations/conv_2026-12-15_gnp_build.json.gz",
        "/Users/grimgram/.convo/conversations/conv_2026-12-15_sets_lean.json.gz",
    ];

    let mut corpus = Vec::new();
    for path in archives {
        let raw = gunzip(path);
        println!("{}: {} bytes", path.rsplit('/').next().unwrap(), raw.len());
        report(&raw);
        corpus.extend_from_slice(&raw);
    }
    println!("combined corpus: {} bytes", corpus.len());
    report(&corpus);
}

fn report(raw: &[u8]) {
    let brotli = brotli_compress(raw);
    println!("  brotli-11: {:>6} bytes", brotli.len());
    for order in [2, 3, 4, 5, 6] {
        let compressed = ppm_compress(raw, order);
        let restored = ppm_decompress(&compressed, order, raw.len());
        assert_eq!(restored, raw, "ppm-{order} roundtrip failed");
        let ratio = 100.0 * compressed.len() as f64 / raw.len() as f64;
        println!(
            "  ppm-{}:     {:>6} bytes ({:.1}% of original, {:.1}% of brotli)",
            order,
            compressed.len(),
            ratio,
            100.0 * compressed.len() as f64 / brotli.len() as f64
        );
    }
}
