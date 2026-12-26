//! Re-emit a fixed flat PM32 corpus. Never load or execute native code.
use r86::chipjit;
use r86::x86::jit::{compile, decode, links, t32::lower};
use std::collections::HashSet;
use std::io::{BufRead, BufReader};

// Flat ES, SS and DS with writes and a 32-bit stack, as required at capture.
const FACTS: u32 = 0b1101 | (0b1101 << 8) | lower::STACK_FACT;
const MIB: f64 = 1_048_576.0;
const MAX_INSTRUCTIONS: usize = 32;

#[derive(Hash, Eq, PartialEq)]
struct Sample {
    ip: u32,
    backing: u32,
    source: Vec<u8>,
}

fn parse(line: &str) -> Option<(Sample, u32)> {
    let mut fields = line.split_ascii_whitespace();
    let ip = u32::from_str_radix(fields.next()?, 16).ok()?;
    let backing = u32::from_str_radix(fields.next()?, 16).ok()?;
    let a32 = fields.next()?.parse::<u32>().ok()?;
    let hex = fields.next()?;
    if fields.next().is_some()
        || a32 == 0
        || a32 % 4 != 0
        || !hex.is_ascii()
        || hex.len() % 2 != 0
        || hex.len() > 2 * MAX_INSTRUCTIONS * 15
        || (ip ^ backing) & 4095 != 0
        || (ip & 4095) as usize + hex.len() / 2 > 4096
    {
        return None;
    }
    let source = (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16))
        .collect::<Result<_, _>>()
        .ok()?;
    Some((
        Sample {
            ip,
            backing,
            source,
        },
        a32,
    ))
}

#[derive(Default)]
struct Counts {
    // One byte per input line. Duplicates and unsupported rows stay zero.
    matched: Vec<u8>,
    unique: u64,
    blocks: u64,
    source: u64,
    instructions: u64,
    a32: u64,
    thumb: u64,
    thumb_arena: u64,
    rv32: u64,
    a64: u64,
}

impl Counts {
    fn measure(&mut self, sample: &Sample, a32: u32) -> Result<(), String> {
        self.unique += 1;
        let ip = sample.ip;
        let bytes = &sample.source;
        let x86 = decode::block_extended(bytes, ip, MAX_INSTRUCTIONS);
        // A short prefix is a coverage miss. Never count it as a smaller block.
        if x86.instructions.is_empty() || x86.byte_len != bytes.len() {
            return Ok(());
        }
        let Some(t) = lower::block(&x86, FACTS | lower::STACK32_FACT) else {
            return Ok(());
        };
        let Some(rv) = chipjit::compile::block(bytes, ip, 0, u32::MAX, MAX_INSTRUCTIONS) else {
            return Ok(());
        };
        if t.bytes != bytes.len()
            || rv.source_bytes != bytes.len()
            || t.instructions != rv.instructions
            || t.instructions as usize != x86.instructions.len()
        {
            return Ok(());
        }
        let page = links::Page {
            eip_start: ip & !4095,
        };
        let arm64 = compile::block(&x86, Some(page), FACTS)
            .map_err(|e| format!("A64 emission at {ip:#x} failed: {e:?}"))?;
        self.blocks += 1;
        self.source += bytes.len() as u64;
        self.instructions += u64::from(t.instructions);
        self.a32 += u64::from(a32);
        self.thumb += 2 * t.code.len() as u64;
        self.thumb_arena += t.arena_bytes() as u64;
        self.rv32 += 4 * rv.words.len() as u64;
        self.a64 += 4 * arm64.words.len() as u64;
        Ok(())
    }
}

fn measure(input: impl BufRead) -> Result<Counts, String> {
    let mut seen = HashSet::new();
    let mut count = Counts::default();
    for (i, line) in input.lines().enumerate() {
        let line = line.map_err(|e| e.to_string())?;
        let (sample, a32) = parse(&line).ok_or_else(|| format!("invalid corpus line {}", i + 1))?;
        let before = count.blocks;
        if !seen.contains(&sample) {
            count.measure(&sample, a32)?;
            seen.insert(sample);
        }
        count.matched.push(u8::from(count.blocks != before));
    }
    if count.blocks == 0 {
        return Err("no complete blocks shared by all emitters".into());
    }
    Ok(count)
}

fn main() -> Result<(), String> {
    let mut args = std::env::args_os().skip(1);
    let path = args.next().ok_or("usage: jit_capacity CORPUS [MATCHES]")?;
    let matches = args.next();
    if args.next().is_some() {
        return Err("usage: jit_capacity CORPUS [MATCHES]".into());
    }
    let f = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let c = measure(BufReader::new(f))?;
    if let Some(path) = matches {
        use std::io::Write;
        std::fs::File::create_new(path)
            .and_then(|mut f| f.write_all(&c.matched))
            .map_err(|e| e.to_string())?;
    }
    println!(
        "backend,unique_inputs,matched_blocks,x86_bytes,x86_instructions,code_bytes,arena_bytes,bytes_per_block,blocks_per_mib"
    );
    for (name, code, arena) in [
        ("a32_capture", c.a32, c.a32),
        ("thumb", c.thumb, c.thumb_arena),
        ("r86chip", c.rv32, c.rv32),
        ("a64", c.a64, c.a64),
    ] {
        let mean = arena as f64 / c.blocks as f64;
        println!(
            "{name},{},{},{},{},{code},{arena},{mean:.2},{:.1}",
            c.unique,
            c.blocks,
            c.source,
            c.instructions,
            MIB / mean
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn repeated_and_partial_blocks_do_not_skew_density() {
        // INC EAX, then a duplicate and a truncated MOV EAX, imm32 after INC.
        let c = measure(&b"1000 3000 80 40\n1000 3000 80 40\n2000 4000 80 40b8\n"[..]).unwrap();
        assert_eq!(
            (c.unique, c.blocks, c.source, c.instructions, c.a32),
            (2, 1, 1, 1, 80)
        );
        assert_eq!(c.matched, [1, 0, 0]);
        assert_eq!(c.thumb_arena, c.thumb.next_multiple_of(4) + 4);
        assert!(c.rv32 > 0 && c.a64 > 0);
    }
    #[test]
    fn invalid_corpus_is_not_a_measurement() {
        for bad in [
            "",
            "1000 1000 4 0",
            "1000 1000 4 ZZ",
            "1fff 4fff 4 4040",
            "1000 1001 4 40",
            "1000 1000 4 b8",
        ] {
            assert!(measure(bad.as_bytes()).is_err());
        }
    }
}
