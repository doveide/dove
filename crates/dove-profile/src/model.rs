//! The one model every profile is read into: samples, each a stack of frames
//! (a function and a line), with a time and a weight.
//!
//! Tables reference each other by index, as the Firefox profile format does,
//! so a large profile is a handful of flat vectors. Stacks are interned: a
//! stack is its leaf frame plus the stack it was called from, and a parent
//! always has a lower index than its children.

use std::{collections::HashMap, path::PathBuf};

/// Who recorded a profile.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// samply (Linux perf events, macOS, Windows ETW): any native code.
    Samply,
    /// Go's runtime profiler (`go test -cpuprofile`, `net/http/pprof`), or
    /// any other `profile.proto`.
    Pprof,
    /// py-spy's speedscope output.
    PySpy,
    /// dotnet-trace's speedscope output.
    DotnetTrace,
    /// Any other speedscope file.
    Speedscope,
}

impl Source {
    pub fn label(self) -> &'static str {
        match self {
            Source::Samply => "samply",
            Source::Pprof => "pprof",
            Source::PySpy => "py-spy",
            Source::DotnetTrace => "dotnet-trace",
            Source::Speedscope => "speedscope",
        }
    }
}

/// A binary or library code ran in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Module {
    /// Its file name (`hot.exe`, `libc.so.6`).
    pub name: String,
    /// Where it was loaded from, when the profile says.
    pub path: Option<PathBuf>,
    /// Its debug file (a `.pdb`), when the profile says.
    pub debug_path: Option<PathBuf>,
}

/// A function.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Func {
    pub name: String,
    /// Its source file, when known.
    pub file: Option<PathBuf>,
    /// The line it starts at (1-based); 0 when unknown.
    pub line: u32,
    /// The module it is in ([`Profile::modules`]).
    pub module: Option<u32>,
}

/// A place in a function a sample was in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Frame {
    pub func: u32,
    /// The source line (1-based); 0 when unknown.
    pub line: u32,
    /// The instruction, relative to the module's image base. For callers
    /// this is the return address minus one, so it falls in the call.
    pub address: Option<u64>,
}

/// A call stack: its innermost frame, and the stack that frame was called
/// from (`None` at the root).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Stack {
    pub parent: Option<u32>,
    pub frame: u32,
}

/// A thread (a speedscope profile, a samply thread).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Thread {
    pub name: String,
    pub pid: String,
    pub tid: String,
}

/// One sample: the stack it caught, when and how much time it stands for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sample {
    pub stack: u32,
    /// Nanoseconds since the profile started; NaN when the format has no
    /// sample times (pprof).
    pub time: f64,
    /// The CPU time it stands for, in nanoseconds.
    pub weight: f64,
    pub thread: u32,
}

/// A profile, whatever recorded it.
#[derive(Clone, Debug, Default)]
pub struct Profile {
    /// The program profiled, or the file's name.
    pub name: String,
    pub source: Option<Source>,
    /// What was sampled: "cpu" for CPU time, "wall" for wall-clock time.
    pub kind: &'static str,
    /// How long the recording ran, in nanoseconds.
    pub duration: f64,
    /// Time between samples, in nanoseconds.
    pub interval: f64,
    pub modules: Vec<Module>,
    pub funcs: Vec<Func>,
    pub frames: Vec<Frame>,
    pub stacks: Vec<Stack>,
    pub threads: Vec<Thread>,
    pub samples: Vec<Sample>,
}

impl Profile {
    /// The CPU time of every sample, in nanoseconds.
    pub fn total_weight(&self) -> f64 {
        self.samples.iter().map(|sample| sample.weight).sum()
    }

    /// Whether samples carry times (the timeline can be drawn).
    pub fn has_times(&self) -> bool {
        self.samples.first().is_some_and(|sample| sample.time.is_finite())
    }

    /// The frames of `stack`, root first.
    pub fn stack_frames(&self, stack: u32) -> Vec<u32> {
        let mut frames = Vec::new();
        let mut at = Some(stack);
        while let Some(index) = at {
            let entry = self.stacks[index as usize];
            frames.push(entry.frame);
            at = entry.parent;
        }
        frames.reverse();
        frames
    }

    /// The function of `frame`.
    pub fn func_of(&self, frame: u32) -> &Func {
        &self.funcs[self.frames[frame as usize].func as usize]
    }
}

/// Builds a [`Profile`]'s tables with each function, frame and stack stored
/// once.
#[derive(Default)]
pub struct Builder {
    pub profile: Profile,
    funcs: HashMap<(String, Option<PathBuf>, Option<u32>), u32>,
    frames: HashMap<Frame, u32>,
    stacks: HashMap<Stack, u32>,
    modules: HashMap<String, u32>,
}

impl Builder {
    pub fn new(name: impl Into<String>, source: Source, kind: &'static str) -> Self {
        Self {
            profile: Profile {
                name: name.into(),
                source: Some(source),
                kind,
                ..Profile::default()
            },
            ..Self::default()
        }
    }

    /// The module with this name (and path), added the first time.
    pub fn module(&mut self, name: &str, path: Option<PathBuf>, debug_path: Option<PathBuf>) -> u32 {
        let key = path
            .as_ref()
            .map_or_else(|| name.to_owned(), |path| path.to_string_lossy().into_owned());
        if let Some(&index) = self.modules.get(&key) {
            return index;
        }
        let index = self.profile.modules.len() as u32;
        self.profile.modules.push(Module {
            name: name.to_owned(),
            path,
            debug_path,
        });
        self.modules.insert(key, index);
        index
    }

    /// The function with this name, file and module, added the first time
    /// (with `line` as where it starts; a later non-zero line fills one
    /// still unknown).
    pub fn func(&mut self, name: &str, file: Option<PathBuf>, line: u32, module: Option<u32>) -> u32 {
        let key = (name.to_owned(), file, module);
        if let Some(&index) = self.funcs.get(&key) {
            let func = &mut self.profile.funcs[index as usize];
            if func.line == 0 {
                func.line = line;
            }
            return index;
        }
        let index = self.profile.funcs.len() as u32;
        self.profile.funcs.push(Func {
            name: key.0.clone(),
            file: key.1.clone(),
            line,
            module,
        });
        self.funcs.insert(key, index);
        index
    }

    pub fn frame(&mut self, func: u32, line: u32, address: Option<u64>) -> u32 {
        let frame = Frame { func, line, address };
        if let Some(&index) = self.frames.get(&frame) {
            return index;
        }
        let index = self.profile.frames.len() as u32;
        self.profile.frames.push(frame);
        self.frames.insert(frame, index);
        index
    }

    pub fn stack(&mut self, parent: Option<u32>, frame: u32) -> u32 {
        let stack = Stack { parent, frame };
        if let Some(&index) = self.stacks.get(&stack) {
            return index;
        }
        let index = self.profile.stacks.len() as u32;
        self.profile.stacks.push(stack);
        self.stacks.insert(stack, index);
        index
    }

    /// The stack of `frames`, root first. `None` for no frames.
    pub fn stack_of(&mut self, frames: impl IntoIterator<Item = u32>) -> Option<u32> {
        let mut stack = None;
        for frame in frames {
            stack = Some(self.stack(stack, frame));
        }
        stack
    }

    pub fn thread(&mut self, thread: Thread) -> u32 {
        self.profile.threads.push(thread);
        (self.profile.threads.len() - 1) as u32
    }

    pub fn sample(&mut self, stack: u32, time: f64, weight: f64, thread: u32) {
        self.profile.samples.push(Sample {
            stack,
            time,
            weight,
            thread,
        });
    }

    pub fn finish(mut self) -> Profile {
        let profile = &mut self.profile;
        if profile.duration <= 0. {
            profile.duration = match profile.has_times() {
                true => {
                    let (first, last) = profile.samples.iter().fold((f64::MAX, f64::MIN), |(lo, hi), sample| {
                        (lo.min(sample.time), hi.max(sample.time + sample.weight))
                    });
                    (last - first).max(0.)
                }
                false => profile.total_weight(),
            };
        }
        self.profile
    }
}
