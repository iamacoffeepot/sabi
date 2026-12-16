//! `wasi_snapshot_preview1` as the run contract answers it (`contracts/README.md`, "Running a program"), with no
//! engine and no operating system behind it. A program gets exactly what the contract lists and nothing of the
//! host: the files are a tree in memory, the clock and the random bytes are fixed sequences, the environment is
//! empty, and there is no network.
//!
//! One implementation for both places the calls are answered. The runner (`sabi-run`) answers them from outside the
//! instance: it registers each function of [`calls`] on a Wasmtime linker, reaches the program's memory as a slice
//! ([`SliceMemory`]) and reads store artifacts from host files. Team adapter answers them from inside the module, for
//! the owner's runtime, which allows a module no imports: there the memory is the module's own ([`Memory`]) and an
//! artifact is bytes in memory ([`Content`]).
//!
//! By default the crate depends on nothing and uses the standard library only for collections, `Arc` and the `Read`
//! and `Write` traits: nothing here calls the operating system, so it can be linked into the module whose calls it
//! answers. Enabling the optional `wasmtime` feature exports `link` and `Exit` to register all 46 preview 1 calls
//! (including `proc_exit`) on a Wasmtime linker.

pub mod calls;
mod device;
mod errno;
pub mod expansion;
mod files;
mod fixed;
#[cfg(feature = "wasmtime")]
mod macro_host;
mod memory;
#[cfg(feature = "wasmtime")]
mod wasmtime_link;

pub use device::{HostStream, MACRO_HOST_PATH, StreamFactory};
pub use errno::{Errno, Outcome};
pub use files::{Content, Directory, File, Files, Node, Reading};
pub use fixed::{Clock, Random, STEP_NANOS};
#[cfg(feature = "wasmtime")]
pub use macro_host::{MacroHostConfig, ModuleLoader, StderrFactory, WasmtimeMacroHost};
pub use memory::{Memory, SliceMemory};
#[cfg(feature = "wasmtime")]
pub use wasmtime_link::{Exit, link};

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::{self, Read, Write};
use std::mem;

/// What one descriptor number refers to.
pub enum Descriptor {
    /// A number nothing is open at.
    Closed,
    /// Standard input.
    Input,
    /// Standard output.
    Output,
    /// Standard error.
    Error,
    /// A directory handed to the program at start, under the name it sees it by.
    Preopened { node: usize, name: String },
    /// A directory the program opened.
    Directory { node: usize },
    /// A store artifact open for reading.
    Artifact { node: usize, reading: Box<dyn Reading>, position: u64 },
    /// A file the program wrote, open for reading and writing.
    Written { node: usize, position: u64, append: bool },
    /// A host-backed virtual stream device opened via `path_open`.
    Device { node: usize, stream: Box<dyn HostStream> },
}

impl Descriptor {
    /// A descriptor for what this one refers to in `files`, at the same position: an artifact is opened again.
    fn copy(&self, files: &Files) -> Result<Self, Errno> {
        let copy = match self {
            Self::Closed => Self::Closed,
            Self::Input => Self::Input,
            Self::Output => Self::Output,
            Self::Error => Self::Error,
            Self::Preopened { node, name } => Self::Preopened { node: *node, name: name.clone() },
            Self::Directory { node } => Self::Directory { node: *node },
            Self::Artifact { node, position, .. } => {
                let Node::File(File::Artifact(content)) = files.node(*node) else {
                    return Err(Errno::BADF);
                };
                Self::Artifact { node: *node, reading: content.open()?, position: *position }
            }
            Self::Written { node, position, append } => {
                Self::Written { node: *node, position: *position, append: *append }
            }
            Self::Device { .. } => return Err(Errno::BADF),
        };
        Ok(copy)
    }
}

/// A program's world apart from its three standard streams: the tree, what each descriptor number refers to, the
/// arguments and the environment, and how far the clock and the random bytes have run.
///
/// It is what a runner keeps of the world of a program that has returned to it part of the way through its work,
/// to give that program its world again in another instance ([`Wasi::world`], [`Wasi::enter`]). The streams are
/// not in it: they are the run's, and whatever the program wrote to them has left the program.
pub struct World {
    files: Files,
    descriptors: Vec<Descriptor>,
    arguments: Vec<Vec<u8>>,
    environment: Vec<Vec<u8>>,
    clock: Clock,
    random: Random,
}

impl World {
    /// A world of copies of these parts, which shares nothing with them that a program can change: its own bytes
    /// for every file a program wrote, and its own descriptor at every open number.
    fn of(
        files: &Files,
        descriptors: &[Descriptor],
        arguments: &[Vec<u8>],
        environment: &[Vec<u8>],
        clock: &Clock,
        random: &Random,
    ) -> Result<Self, Errno> {
        let copied: Result<Vec<Descriptor>, Errno> =
            descriptors.iter().map(|descriptor| descriptor.copy(files)).collect();
        Ok(Self {
            files: files.clone(),
            descriptors: copied?,
            arguments: arguments.to_vec(),
            environment: environment.to_vec(),
            clock: clock.clone(),
            random: random.clone(),
        })
    }

    /// A second world like this one, for a kept world that is given to more than one instance.
    ///
    /// # Errors
    ///
    /// As [`Wasi::world`].
    pub fn copy(&self) -> Result<Self, Errno> {
        Self::of(&self.files, &self.descriptors, &self.arguments, &self.environment, &self.clock, &self.random)
    }
}

/// What a traced run's calls came to: for finding the calls a real program makes and the ones it is refused.
#[derive(Default)]
struct Trace {
    /// How often each call ended with each error number; 0 is success.
    counts: BTreeMap<(&'static str, u16), u64>,
    /// The first refused calls, each with the path it named if it named one.
    refused: Vec<String>,
    /// The path the call now being answered named.
    path: String,
}

/// The most refused calls a trace lists one by one.
const TRACE_REFUSED_LISTED: usize = 400;

/// Everything one program instance sees through preview 1.
pub struct Wasi<I = Box<dyn Read + Send>, O = Box<dyn Write + Send>, E = Box<dyn Write + Send>> {
    files: Files,
    descriptors: Vec<Descriptor>,
    arguments: Vec<Vec<u8>>,
    /// Each variable as `name=value`, in the order given. Empty for every program unless variables are added.
    environment: Vec<Vec<u8>>,
    clock: Clock,
    random: Random,
    input: I,
    output: O,
    error: E,
    session_error: Box<dyn Fn() -> Box<dyn Write + Send> + Send>,
    /// The trace of this run's calls, when one was asked for with [`Wasi::trace_calls`] before the program ran:
    /// none means the run is not traced, and it never becomes traced later.
    trace: Option<Trace>,
}

impl Wasi {
    /// A program's world: `files`, of which it reaches only what [`Wasi::preopen`] hands it, the one argument
    /// `program`, and the three standard streams as boxed trait objects.
    #[must_use]
    pub fn new(
        files: Files,
        input: Box<dyn Read + Send>,
        output: Box<dyn Write + Send>,
        error: Box<dyn Write + Send>,
    ) -> Self {
        Self::with_streams(files, input, output, error)
    }
}

impl<I, O, E> Wasi<I, O, E> {
    /// A program's world with caller-owned standard streams (no boxing or interior mutability required); retrieve
    /// the tree and output streams on teardown with [`Wasi::into_parts`].
    #[must_use]
    pub fn with_streams(files: Files, input: I, output: O, error: E) -> Self {
        Self {
            files,
            descriptors: vec![Descriptor::Input, Descriptor::Output, Descriptor::Error],
            arguments: vec![b"program".to_vec()],
            environment: Vec::new(),
            clock: Clock::default(),
            random: Random::default(),
            input,
            output,
            error,
            session_error: Box::new(|| Box::new(io::sink())),
            trace: None,
        }
    }

    /// Switches `clock_time_get` from the deterministic synthetic counter to the host's real monotonic clock.
    /// Intended for profiling (for example running `analyse.wasm` with `-Z time-passes`); keep the default fixed
    /// clock for reproducible builds.
    pub fn use_host_clock(&mut self) {
        self.clock = Clock::host();
    }

    /// Counts every call this program makes and keeps the refused ones, for [`Wasi::note_trace`].
    pub fn trace_calls(&mut self) {
        self.trace = Some(Trace::default());
    }

    /// The path the call being answered names, kept for the trace.
    fn names(&mut self, path: &str) {
        if let Some(trace) = &mut self.trace {
            trace.path = path.to_string();
        }
    }

    /// Records how the call `name` ended, for a traced run: whoever dispatches the calls says so after each.
    pub fn answered(&mut self, name: &'static str, errno: u16) {
        let Some(trace) = &mut self.trace else {
            return;
        };
        *trace.counts.entry((name, errno)).or_default() += 1;
        let path = mem::take(&mut trace.path);
        if errno != 0 && trace.refused.len() < TRACE_REFUSED_LISTED {
            trace.refused.push(format!("{name} errno={errno} path={path:?}"));
        }
    }

    /// Adds an argument after those the program already has.
    pub fn argument(&mut self, argument: &str) {
        self.arguments.push(argument.as_bytes().to_vec());
    }

    /// Replaces the program's command-line arguments (including `argv[0]`).
    pub fn set_args<S: AsRef<str>>(&mut self, args: impl IntoIterator<Item = S>) {
        self.arguments = args.into_iter().map(|arg| arg.as_ref().as_bytes().to_vec()).collect();
    }

    /// Sets one variable of the program's environment, after those it already has. The caller gives no name twice
    /// and no name or value that an environment cannot hold.
    pub fn variable(&mut self, name: &str, value: &str) {
        self.environment.push(format!("{name}={value}").into_bytes());
    }

    /// Replaces the program's environment variables with `(name, value)` pairs.
    pub fn set_env<K: AsRef<str>, V: AsRef<str>>(&mut self, env: impl IntoIterator<Item = (K, V)>) {
        self.environment =
            env.into_iter().map(|(name, value)| format!("{}={}", name.as_ref(), value.as_ref()).into_bytes()).collect();
    }

    /// A copy of this world as it is now, which shares nothing with it that the program can change: its own
    /// bytes for every file the program wrote, and its own descriptor at every open number.
    ///
    /// # Errors
    ///
    /// The error number an artifact answers when it is opened again for a descriptor that was reading it.
    pub fn world(&self) -> Result<World, Errno> {
        World::of(&self.files, &self.descriptors, &self.arguments, &self.environment, &self.clock, &self.random)
    }

    /// Makes `world` this program's world, in place of the one it had. The standard streams, the trace and the
    /// source of a macro session's standard error stay as they were.
    pub fn enter(&mut self, world: World) {
        let World { files, descriptors, arguments, environment, clock, random } = world;
        self.files = files;
        self.descriptors = descriptors;
        self.arguments = arguments;
        self.environment = environment;
        self.clock = clock;
        self.random = random;
    }

    /// The tree, for whoever lays out the program's world to add to it: a runner that gives a paused program a
    /// task places the task beside the program's input.
    pub const fn files_mut(&mut self) -> &mut Files {
        &mut self.files
    }

    /// Hands the program the directory `node` under `name`, such as `/`.
    pub fn preopen(&mut self, name: &str, node: usize) {
        self.descriptors.push(Descriptor::Preopened { node, name: name.to_string() });
    }

    /// Makes `error` the source of the standard error stream of each macro session this program starts: called
    /// each time one starts.
    pub fn error_for_sessions(&mut self, error: Box<dyn Fn() -> Box<dyn Write + Send> + Send>) {
        self.session_error = error;
    }

    /// A standard error stream for one macro session.
    #[must_use]
    pub fn error_for_session(&self) -> Box<dyn Write + Send> {
        (self.session_error)()
    }

    fn descriptor(&mut self, number: u32) -> Result<&mut Descriptor, Errno> {
        match self.descriptors.get_mut(number as usize) {
            None | Some(Descriptor::Closed) => Err(Errno::BADF),
            Some(open) => Ok(open),
        }
    }

    /// The tree node of the directory open at `number`.
    fn directory(&mut self, number: u32) -> Result<usize, Errno> {
        match self.descriptor(number)? {
            Descriptor::Preopened { node, .. } | Descriptor::Directory { node } => Ok(*node),
            _ => Err(Errno::NOTDIR),
        }
    }

    /// Opens `descriptor` at the lowest free number.
    fn open(&mut self, descriptor: Descriptor) -> u32 {
        let free = self.descriptors.iter().position(|slot| matches!(slot, Descriptor::Closed));
        let number = free.unwrap_or(self.descriptors.len());
        if number == self.descriptors.len() {
            self.descriptors.push(descriptor);
        } else {
            self.descriptors[number] = descriptor;
        }
        u32::try_from(number).unwrap_or(u32::MAX)
    }
}

impl<I, O, E: Write> Wasi<I, O, E> {
    /// Writes to the run's standard error from the runner's side.
    pub fn note(&mut self, text: &str) {
        let _ = self.error.write_all(text.as_bytes());
    }

    /// Writes the trace, if the run was traced, to the run's standard error.
    pub fn note_trace(&mut self) {
        let Some(trace) = self.trace.take() else {
            return;
        };
        let mut text = String::from("\nsabi-run: preview 1 calls of this run (errno 0 is success)\n");
        for ((name, errno), count) in &trace.counts {
            let _ = writeln!(text, "sabi-run: called name={name} errno={errno} count={count}");
        }
        for refused in &trace.refused {
            let _ = writeln!(text, "sabi-run: refused {refused}");
        }
        self.note(&text);
    }
}

impl<I, O: Write, E: Write> Wasi<I, O, E> {
    /// Flushes standard output and standard error and returns the tree and both output streams.
    #[must_use]
    pub fn into_parts(mut self) -> (Files, O, E) {
        let _ = self.output.flush();
        let _ = self.error.flush();
        (self.files, self.output, self.error)
    }

    /// The tree as the program left it.
    #[must_use]
    pub fn into_files(self) -> Files {
        self.into_parts().0
    }
}

#[cfg(test)]
mod tests {
    use super::{Descriptor, File, Files, Node, Wasi};
    use crate::SliceMemory;
    use crate::calls::fd_renumber;
    use std::io;
    use std::sync::Arc;

    fn quiet(files: Files) -> Wasi {
        Wasi::new(files, Box::new(io::empty()), Box::new(io::sink()), Box::new(io::sink()))
    }

    #[test]
    #[allow(clippy::unwrap_used, reason = "test assertions")]
    fn a_world_copied_and_entered_is_the_world_it_was_copied_from_and_apart_from_it() {
        // The bugs this catches, of a paused program that goes on in another instance: a file it wrote shared
        // with the world it left, so that what is written there later shows in the copy; a descriptor forgotten
        // or opened again at its start (the compiler's standard output is a file open at descriptor 1 while its
        // own stream waits at another number, and text is lost or doubled with no error); the place a descriptor
        // had reached in an artifact lost; and a clock or random sequence that starts over, which gives the
        // program the same "new" bytes twice.
        let mut files = Files::new();
        let out = files.place_directory(Files::ROOT, "out", true);
        let input = files.place_artifact(Files::ROOT, "input", Box::new(Arc::<[u8]>::from(&b"artifact"[..])));
        let mut wasi = quiet(files);
        let mut bytes = [0_u8; 0];
        let mut guest = SliceMemory::new(&mut bytes);

        let text = wasi.files.create_file(out, "text").unwrap();
        wasi.files.written(text).unwrap().extend_from_slice(b"before");
        let aside = wasi.open(Descriptor::Directory { node: out });
        fd_renumber(&mut guest, &mut wasi, 1, aside).unwrap();
        let held = wasi.open(Descriptor::Written { node: text, position: 6, append: false });
        let Node::File(File::Artifact(content)) = wasi.files.node(input) else {
            panic!("an artifact was placed")
        };
        let reading = content.open().unwrap();
        let read = wasi.open(Descriptor::Artifact { node: input, reading, position: 4 });
        wasi.clock.read(1).unwrap();
        wasi.random.fill(&mut [0_u8; 8]);

        let world = wasi.world().unwrap();

        // The world left goes on, and what it comes to is what the copy must come to and must not already show.
        wasi.files.written(text).unwrap().extend_from_slice(b" and after");
        wasi.descriptors[held as usize] = Descriptor::Closed;
        let next_tick = wasi.clock.read(1).unwrap();
        let mut next_bytes = [0_u8; 8];
        wasi.random.fill(&mut next_bytes);

        let mut moved = quiet(Files::new());
        moved.enter(world);
        assert_eq!(moved.files.written(text).unwrap().as_slice(), b"before");
        assert!(matches!(moved.descriptors[aside as usize], Descriptor::Output));
        let Descriptor::Written { node, position: 6, append: false } = moved.descriptors[held as usize] else {
            panic!("the file at standard output's number is open where it was")
        };
        assert_eq!(node, text);
        let Descriptor::Artifact { reading, position: 4, .. } = &mut moved.descriptors[read as usize] else {
            panic!("the artifact is open where it was")
        };
        let mut rest = [0_u8; 4];
        assert_eq!(reading.read_at(4, &mut rest), Ok(4));
        assert_eq!(&rest, b"fact");

        assert_eq!(moved.clock.read(1).unwrap(), next_tick);
        let mut moved_bytes = [0_u8; 8];
        moved.random.fill(&mut moved_bytes);
        assert_eq!(moved_bytes, next_bytes);
    }

    #[test]
    fn a_standard_stream_moves_aside_and_the_next_open_takes_its_number() {
        // The bug this catches: the analyse program gathers what the compiler prints by moving descriptor 1 to
        // another open number, opening a file (which must land on 1, the lowest closed number), and moving the
        // stream back at the end. If `fd_renumber` refused a standard stream, or an open took any other number, the
        // compiler's standard output would go to the run's log and the result's text would be empty, with no error.
        let mut wasi = Wasi::new(Files::new(), Box::new(io::empty()), Box::new(io::sink()), Box::new(io::sink()));
        let mut bytes = [0_u8; 0];
        let mut guest = SliceMemory::new(&mut bytes);

        let aside = wasi.open(Descriptor::Directory { node: 0 });
        assert!(fd_renumber(&mut guest, &mut wasi, 1, aside).is_ok());
        assert!(matches!(wasi.descriptors[aside as usize], Descriptor::Output));
        assert!(matches!(wasi.descriptors[1], Descriptor::Closed));

        let file = wasi.open(Descriptor::Directory { node: 0 });
        assert_eq!(file, 1);

        assert!(fd_renumber(&mut guest, &mut wasi, aside, 1).is_ok());
        assert!(matches!(wasi.descriptors[1], Descriptor::Output));
        assert!(matches!(wasi.descriptors[aside as usize], Descriptor::Closed));
    }

    #[test]
    #[allow(clippy::unwrap_used, reason = "test assertions")]
    fn with_streams_returns_unboxed_outputs_and_replaces_args_and_env() {
        use crate::calls::{args_get, args_sizes_get, environ_get, environ_sizes_get, fd_write};

        let mut wasi = Wasi::with_streams(Files::new(), io::empty(), Vec::<u8>::new(), Vec::<u8>::new());
        wasi.set_args(["rustfmt.wasm", "--edition", "2024"]);
        wasi.set_env([("RUST_BACKTRACE", "1"), ("COLOR", "never")]);

        let mut mem = [0_u8; 256];
        let mut guest = SliceMemory::new(&mut mem);

        args_sizes_get(&mut guest, &mut wasi, 0, 4).unwrap();
        assert_eq!(u32::from_le_bytes(mem[0..4].try_into().unwrap()), 3);
        let args_buf_size = u32::from_le_bytes(mem[4..8].try_into().unwrap());
        assert_eq!(args_buf_size as usize, "rustfmt.wasm\0--edition\x002024\0".len());
        let mut guest = SliceMemory::new(&mut mem);
        args_get(&mut guest, &mut wasi, 16, 48).unwrap();
        assert_eq!(&mem[48..48 + args_buf_size as usize], b"rustfmt.wasm\0--edition\x002024\0");

        let mut guest = SliceMemory::new(&mut mem);
        environ_sizes_get(&mut guest, &mut wasi, 0, 4).unwrap();
        assert_eq!(u32::from_le_bytes(mem[0..4].try_into().unwrap()), 2);
        let env_buf_size = u32::from_le_bytes(mem[4..8].try_into().unwrap());
        assert_eq!(env_buf_size as usize, "RUST_BACKTRACE=1\0COLOR=never\0".len());
        let mut guest = SliceMemory::new(&mut mem);
        environ_get(&mut guest, &mut wasi, 16, 128).unwrap();
        assert_eq!(&mem[128..128 + env_buf_size as usize], b"RUST_BACKTRACE=1\0COLOR=never\0");

        // Write to stdout (fd 1) and stderr (fd 2), then recover both Vec<u8> directly via into_parts.
        mem[200..205].copy_from_slice(b"hello");
        mem[208..213].copy_from_slice(b"err!!");
        mem[0..4].copy_from_slice(&200_u32.to_le_bytes());
        mem[4..8].copy_from_slice(&5_u32.to_le_bytes());
        let mut guest = SliceMemory::new(&mut mem);
        fd_write(&mut guest, &mut wasi, 1, 0, 1, 8).unwrap();

        mem[0..4].copy_from_slice(&208_u32.to_le_bytes());
        mem[4..8].copy_from_slice(&5_u32.to_le_bytes());
        let mut guest = SliceMemory::new(&mut mem);
        fd_write(&mut guest, &mut wasi, 2, 0, 1, 8).unwrap();

        let (_files, stdout, stderr) = wasi.into_parts();
        assert_eq!(stdout, b"hello");
        assert_eq!(stderr, b"err!!");
    }

    #[test]
    #[allow(clippy::unwrap_used, reason = "test assertions")]
    fn fd_write_pwrite_and_allocate_return_nospc_at_write_limit() {
        use crate::Errno;
        use crate::calls::{fd_allocate, fd_pwrite, fd_write};

        let mut files = Files::with_write_limit(8);
        let out = files.place_directory(Files::ROOT, "out", true);
        let node = files.create_file(out, "artifact").unwrap();
        let mut wasi = Wasi::with_streams(files, io::empty(), io::sink(), io::sink());
        let fd = wasi.open(Descriptor::Written { node, position: 0, append: false });

        let mut mem = [0_u8; 64];
        mem[32..37].copy_from_slice(b"12345");
        mem[0..4].copy_from_slice(&32_u32.to_le_bytes());
        mem[4..8].copy_from_slice(&5_u32.to_le_bytes());
        let mut guest = SliceMemory::new(&mut mem);
        assert_eq!(fd_write(&mut guest, &mut wasi, fd, 0, 1, 16), Ok(()));
        assert_eq!(fd_write(&mut guest, &mut wasi, fd, 0, 1, 16), Err(Errno::NOSPC));
        assert_eq!(fd_pwrite(&mut guest, &mut wasi, fd, 0, 1, 4, 16), Err(Errno::NOSPC));
        assert_eq!(fd_allocate(&mut guest, &mut wasi, fd, 0, 9), Err(Errno::NOSPC));
        assert_eq!(fd_allocate(&mut guest, &mut wasi, fd, 0, 8), Ok(()));
        assert_eq!(wasi.files.size_bytes(node), 8);
    }

    #[cfg(feature = "wasmtime")]
    #[test]
    #[allow(clippy::unwrap_used, reason = "test assertions")]
    fn wasmtime_link_supports_generic_wasi_and_exit() {
        struct State {
            wasi: Wasi<io::Empty, Vec<u8>, Vec<u8>>,
        }
        impl AsMut<Wasi<io::Empty, Vec<u8>, Vec<u8>>> for State {
            fn as_mut(&mut self) -> &mut Wasi<io::Empty, Vec<u8>, Vec<u8>> {
                &mut self.wasi
            }
        }

        let engine = wasmtime::Engine::default();
        let mut linker = wasmtime::Linker::<State>::new(&engine);
        crate::link(&mut linker).unwrap();
        assert_eq!(crate::Exit(7).0, 7);
        assert_eq!(crate::Exit(7).to_string(), "the program exited with status 7");
    }
}
