//! pprof's `profile.proto`, as Go writes it (`go test -cpuprofile`,
//! `net/http/pprof`, `runtime/pprof`), gzipped or not.
//!
//! A small protobuf reader for just the messages a profile has; field
//! numbers are from
//! <https://github.com/google/pprof/blob/main/proto/profile.proto>.

use std::{collections::HashMap, path::PathBuf};

use crate::model::{Builder, Profile, Source, Thread};

/// A protobuf wire-format reader.
struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

const VARINT: u8 = 0;
const FIXED64: u8 = 1;
const BYTES: u8 = 2;
const FIXED32: u8 = 5;

impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, at: 0 }
    }

    fn done(&self) -> bool {
        self.at >= self.bytes.len()
    }

    fn varint(&mut self) -> Result<u64, String> {
        let mut value = 0u64;
        for shift in (0..64).step_by(7) {
            let byte = *self.bytes.get(self.at).ok_or("Truncated profile")?;
            self.at += 1;
            value |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return Ok(value);
            }
        }
        Err("Malformed varint in profile".into())
    }

    /// The next field's number and wire type.
    fn key(&mut self) -> Result<(u32, u8), String> {
        let key = self.varint()?;
        Ok(((key >> 3) as u32, (key & 7) as u8))
    }

    fn bytes(&mut self) -> Result<&'a [u8], String> {
        let len = self.varint()? as usize;
        let end = self.at.checked_add(len).filter(|end| *end <= self.bytes.len()).ok_or("Truncated profile")?;
        let bytes = &self.bytes[self.at..end];
        self.at = end;
        Ok(bytes)
    }

    fn skip(&mut self, wire: u8) -> Result<(), String> {
        match wire {
            VARINT => {
                self.varint()?;
            }
            FIXED64 => self.at += 8,
            BYTES => {
                self.bytes()?;
            }
            FIXED32 => self.at += 4,
            _ => return Err(format!("Unknown protobuf wire type {wire}")),
        }
        if self.at > self.bytes.len() {
            return Err("Truncated profile".into());
        }
        Ok(())
    }

    /// A repeated integer field, packed or not, appended to `out`.
    fn ints(&mut self, wire: u8, out: &mut Vec<u64>) -> Result<(), String> {
        if wire == BYTES {
            let mut packed = Reader::new(self.bytes()?);
            while !packed.done() {
                out.push(packed.varint()?);
            }
        } else {
            out.push(self.varint()?);
        }
        Ok(())
    }
}

#[derive(Default)]
struct ValueType {
    kind: u64,
    unit: u64,
}

#[derive(Default)]
struct RawSample {
    locations: Vec<u64>,
    values: Vec<u64>,
}

#[derive(Default)]
struct Line {
    function: u64,
    line: i64,
}

#[derive(Default)]
struct Location {
    id: u64,
    mapping: u64,
    address: u64,
    lines: Vec<Line>,
}

#[derive(Default)]
struct Function {
    id: u64,
    name: u64,
    filename: u64,
    start_line: i64,
}

#[derive(Default)]
struct Mapping {
    id: u64,
    memory_start: u64,
    file_offset: u64,
    filename: u64,
}

#[derive(Default)]
struct Raw {
    sample_types: Vec<ValueType>,
    samples: Vec<RawSample>,
    mappings: Vec<Mapping>,
    locations: Vec<Location>,
    functions: Vec<Function>,
    strings: Vec<String>,
    time_nanos: i64,
    duration_nanos: i64,
    period_type: ValueType,
    period: i64,
    default_sample_type: u64,
}

fn value_type(bytes: &[u8]) -> Result<ValueType, String> {
    let mut reader = Reader::new(bytes);
    let mut out = ValueType::default();
    while !reader.done() {
        match reader.key()? {
            (1, VARINT) => out.kind = reader.varint()?,
            (2, VARINT) => out.unit = reader.varint()?,
            (_, wire) => reader.skip(wire)?,
        }
    }
    Ok(out)
}

fn decode(bytes: &[u8]) -> Result<Raw, String> {
    let mut raw = Raw::default();
    let mut reader = Reader::new(bytes);
    while !reader.done() {
        match reader.key()? {
            (1, BYTES) => raw.sample_types.push(value_type(reader.bytes()?)?),
            (2, BYTES) => {
                let mut sample = RawSample::default();
                let mut inner = Reader::new(reader.bytes()?);
                while !inner.done() {
                    match inner.key()? {
                        (1, wire) if wire == BYTES || wire == VARINT => inner.ints(wire, &mut sample.locations)?,
                        (2, wire) if wire == BYTES || wire == VARINT => inner.ints(wire, &mut sample.values)?,
                        (_, wire) => inner.skip(wire)?,
                    }
                }
                raw.samples.push(sample);
            }
            (3, BYTES) => {
                let mut mapping = Mapping::default();
                let mut inner = Reader::new(reader.bytes()?);
                while !inner.done() {
                    match inner.key()? {
                        (1, VARINT) => mapping.id = inner.varint()?,
                        (2, VARINT) => mapping.memory_start = inner.varint()?,
                        (4, VARINT) => mapping.file_offset = inner.varint()?,
                        (5, VARINT) => mapping.filename = inner.varint()?,
                        (_, wire) => inner.skip(wire)?,
                    }
                }
                raw.mappings.push(mapping);
            }
            (4, BYTES) => {
                let mut location = Location::default();
                let mut inner = Reader::new(reader.bytes()?);
                while !inner.done() {
                    match inner.key()? {
                        (1, VARINT) => location.id = inner.varint()?,
                        (2, VARINT) => location.mapping = inner.varint()?,
                        (3, VARINT) => location.address = inner.varint()?,
                        (4, BYTES) => {
                            let mut line = Line::default();
                            let mut fields = Reader::new(inner.bytes()?);
                            while !fields.done() {
                                match fields.key()? {
                                    (1, VARINT) => line.function = fields.varint()?,
                                    (2, VARINT) => line.line = fields.varint()? as i64,
                                    (_, wire) => fields.skip(wire)?,
                                }
                            }
                            location.lines.push(line);
                        }
                        (_, wire) => inner.skip(wire)?,
                    }
                }
                raw.locations.push(location);
            }
            (5, BYTES) => {
                let mut function = Function::default();
                let mut inner = Reader::new(reader.bytes()?);
                while !inner.done() {
                    match inner.key()? {
                        (1, VARINT) => function.id = inner.varint()?,
                        (2, VARINT) => function.name = inner.varint()?,
                        (4, VARINT) => function.filename = inner.varint()?,
                        (5, VARINT) => function.start_line = inner.varint()? as i64,
                        (_, wire) => inner.skip(wire)?,
                    }
                }
                raw.functions.push(function);
            }
            (6, BYTES) => raw.strings.push(String::from_utf8_lossy(reader.bytes()?).into_owned()),
            (9, VARINT) => raw.time_nanos = reader.varint()? as i64,
            (10, VARINT) => raw.duration_nanos = reader.varint()? as i64,
            (11, BYTES) => raw.period_type = value_type(reader.bytes()?)?,
            (12, VARINT) => raw.period = reader.varint()? as i64,
            (14, VARINT) => raw.default_sample_type = reader.varint()?,
            (_, wire) => reader.skip(wire)?,
        }
    }
    Ok(raw)
}

/// Whether `bytes` (decompressed) are a `profile.proto`: they decode, with
/// sample types and a string table.
pub fn sniff(bytes: &[u8]) -> bool {
    decode(bytes).is_ok_and(|raw| !raw.sample_types.is_empty() && !raw.strings.is_empty())
}

/// Read a `profile.proto` (already decompressed).
pub fn parse(bytes: &[u8], name: &str) -> Result<Profile, String> {
    let raw = decode(bytes)?;
    let string = |index: u64| raw.strings.get(index as usize).map(String::as_str).unwrap_or("");

    // The value samples are weighed by: CPU time where the profile has it.
    let pick = raw
        .sample_types
        .iter()
        .position(|kind| string(kind.kind) == "cpu")
        .or_else(|| {
            (raw.default_sample_type != 0)
                .then(|| raw.sample_types.iter().position(|kind| kind.kind == raw.default_sample_type))
                .flatten()
        })
        .unwrap_or(raw.sample_types.len().saturating_sub(1));
    let (kind_name, unit) = raw
        .sample_types
        .get(pick)
        .map_or(("samples", "count"), |kind| (string(kind.kind), string(kind.unit)));
    let period_ns = match string(raw.period_type.unit) {
        "nanoseconds" => raw.period as f64,
        "microseconds" => raw.period as f64 * 1e3,
        "milliseconds" => raw.period as f64 * 1e6,
        _ => 1e7,
    };
    let to_ns = |value: u64| -> f64 {
        match unit {
            "nanoseconds" => value as f64,
            "microseconds" => value as f64 * 1e3,
            "milliseconds" => value as f64 * 1e6,
            "seconds" => value as f64 * 1e9,
            _ => value as f64 * period_ns,
        }
    };
    let kind = match kind_name {
        "cpu" | "samples" => "cpu",
        "wall" => "wall",
        _ => "cpu",
    };

    let mut builder = Builder::new(name, Source::Pprof, kind);
    builder.profile.interval = period_ns;
    builder.profile.duration = raw.duration_nanos.max(0) as f64;

    let mappings: HashMap<u64, &Mapping> = raw.mappings.iter().map(|mapping| (mapping.id, mapping)).collect();
    let functions: HashMap<u64, &Function> = raw.functions.iter().map(|function| (function.id, function)).collect();
    let mut module_of: HashMap<u64, u32> = HashMap::new();
    let mut func_of: HashMap<(u64, Option<u32>), u32> = HashMap::new();
    // Each location as its frames, outermost (caller) first: pprof lists a
    // location's inlined lines innermost first.
    let mut location_frames: HashMap<u64, Vec<u32>> = HashMap::new();
    for location in &raw.locations {
        let mapping = mappings.get(&location.mapping);
        let module = mapping.map(|mapping| {
            *module_of.entry(mapping.id).or_insert_with(|| {
                let path = string(mapping.filename);
                let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
                builder.module(name, (!path.is_empty()).then(|| PathBuf::from(path)), None)
            })
        });
        // The address relative to the binary's image: what disassembly needs.
        let address = mapping
            .filter(|mapping| mapping.memory_start != 0 && location.address >= mapping.memory_start)
            .map(|mapping| location.address - mapping.memory_start + mapping.file_offset)
            .or((location.address != 0).then_some(location.address));
        let mut frames = Vec::with_capacity(location.lines.len().max(1));
        if location.lines.is_empty() {
            let func = builder.func(&format!("0x{:x}", location.address), None, 0, module);
            frames.push(builder.frame(func, 0, address));
        }
        for (depth, line) in location.lines.iter().enumerate().rev() {
            let func = *func_of.entry((line.function, module)).or_insert_with(|| match functions.get(&line.function) {
                Some(function) => {
                    let file = string(function.filename);
                    builder.func(
                        string(function.name),
                        (!file.is_empty()).then(|| PathBuf::from(file)),
                        function.start_line.max(0) as u32,
                        module,
                    )
                }
                None => builder.func("?", None, 0, module),
            });
            // Only the innermost line is at the location's address.
            let at = (depth == 0).then_some(address).flatten();
            frames.push(builder.frame(func, line.line.max(0) as u32, at));
        }
        location_frames.insert(location.id, frames);
    }

    let thread = builder.thread(Thread {
        name: "all goroutines".into(),
        ..Thread::default()
    });
    let mut frames = Vec::new();
    for sample in &raw.samples {
        let value = sample.values.get(pick).copied().unwrap_or(0);
        if value == 0 {
            continue;
        }
        frames.clear();
        // Leaf first in the file; root first here.
        for location in sample.locations.iter().rev() {
            if let Some(location) = location_frames.get(location) {
                frames.extend_from_slice(location);
            }
        }
        let Some(stack) = builder.stack_of(frames.iter().copied()) else {
            continue;
        };
        builder.sample(stack, f64::NAN, to_ns(value), thread);
    }
    if builder.profile.samples.is_empty() {
        return Err("The profile has no samples".into());
    }
    Ok(builder.finish())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Field `number` as a varint.
    fn varint_field(out: &mut Vec<u8>, number: u32, value: u64) {
        varint(out, u64::from(number) << 3);
        varint(out, value);
    }

    fn bytes_field(out: &mut Vec<u8>, number: u32, bytes: &[u8]) {
        varint(out, (u64::from(number) << 3) | 2);
        varint(out, bytes.len() as u64);
        out.extend_from_slice(bytes);
    }

    fn varint(out: &mut Vec<u8>, mut value: u64) {
        loop {
            let byte = (value & 0x7f) as u8;
            value >>= 7;
            if value == 0 {
                out.push(byte);
                return;
            }
            out.push(byte | 0x80);
        }
    }

    /// main → work (inlined into main at one location) → leaf, and main →
    /// leaf directly: CPU time in nanoseconds, packed and unpacked fields.
    fn synthetic() -> Vec<u8> {
        let strings = ["", "samples", "count", "cpu", "nanoseconds", "main", "work", "leaf", "main.go"];
        let mut out = Vec::new();
        for (kind, unit) in [(1, 2), (3, 4)] {
            let mut vt = Vec::new();
            varint_field(&mut vt, 1, kind);
            varint_field(&mut vt, 2, unit);
            bytes_field(&mut out, 1, &vt);
        }
        // Sample 1: leaf (loc 2) ← main+work (loc 1), packed fields.
        let mut sample = Vec::new();
        let mut packed = Vec::new();
        varint(&mut packed, 2);
        varint(&mut packed, 1);
        bytes_field(&mut sample, 1, &packed);
        let mut values = Vec::new();
        varint(&mut values, 3);
        varint(&mut values, 30_000_000);
        bytes_field(&mut sample, 2, &values);
        bytes_field(&mut out, 2, &sample);
        // Sample 2: leaf ← main (loc 3), unpacked fields.
        let mut sample = Vec::new();
        varint_field(&mut sample, 1, 2);
        varint_field(&mut sample, 1, 3);
        varint_field(&mut sample, 2, 1);
        varint_field(&mut sample, 2, 10_000_000);
        bytes_field(&mut out, 2, &sample);
        // Locations: 1 = work line 7 inlined into main line 3; 2 = leaf line
        // 12; 3 = main line 4.
        for (id, lines) in [(1u64, vec![(2u64, 7u64), (1, 3)]), (2, vec![(3, 12)]), (3, vec![(1, 4)])] {
            let mut location = Vec::new();
            varint_field(&mut location, 1, id);
            varint_field(&mut location, 3, 0x1000 + id);
            for (function, line) in lines {
                let mut l = Vec::new();
                varint_field(&mut l, 1, function);
                varint_field(&mut l, 2, line);
                bytes_field(&mut location, 4, &l);
            }
            bytes_field(&mut out, 4, &location);
        }
        for (id, name) in [(1u64, 5u64), (2, 6), (3, 7)] {
            let mut function = Vec::new();
            varint_field(&mut function, 1, id);
            varint_field(&mut function, 2, name);
            varint_field(&mut function, 4, 8);
            varint_field(&mut function, 5, id * 10);
            bytes_field(&mut out, 5, &function);
        }
        for text in strings {
            bytes_field(&mut out, 6, text.as_bytes());
        }
        varint_field(&mut out, 10, 2_000_000_000);
        let mut period_type = Vec::new();
        varint_field(&mut period_type, 1, 3);
        varint_field(&mut period_type, 2, 4);
        bytes_field(&mut out, 11, &period_type);
        varint_field(&mut out, 12, 10_000_000);
        out
    }

    #[test]
    fn reads_samples_inlining_and_cpu_time() {
        let bytes = synthetic();
        assert!(sniff(&bytes));
        let profile = parse(&bytes, "cpu.pprof").unwrap();
        assert_eq!(profile.kind, "cpu");
        assert_eq!(profile.duration, 2e9);
        assert_eq!(profile.samples.len(), 2);
        assert_eq!(profile.samples[0].weight, 30e6);
        assert_eq!(profile.samples[1].weight, 10e6);
        let names = |stack: u32| -> Vec<(String, u32)> {
            profile
                .stack_frames(stack)
                .into_iter()
                .map(|frame| (profile.func_of(frame).name.clone(), profile.frames[frame as usize].line))
                .collect()
        };
        // Inlined frames expand outermost first.
        assert_eq!(
            names(profile.samples[0].stack),
            [("main".into(), 3), ("work".into(), 7), ("leaf".into(), 12)]
        );
        assert_eq!(names(profile.samples[1].stack), [("main".into(), 4), ("leaf".into(), 12)]);
        let main = profile.funcs.iter().find(|func| func.name == "main").unwrap();
        assert_eq!(main.file.as_deref(), Some(std::path::Path::new("main.go")));
        assert_eq!(main.line, 10);
        assert!(!profile.has_times());
    }
}
