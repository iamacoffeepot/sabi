# Architecture

## Pure Three-Stage Pipeline

Compilation is factored into three deterministic `wasm32-wasip1` programs communicating only through content-addressed artifacts (BLAKE3 digests):

```text
SourceTree + Options + LibrarySet
   │
   ▼  analyse.wasm  (rustc_driver_impl + rustc_codegen_cranelift + wasmi)
AnalyseResult { diagnostics, metadata (.rmeta), units: [UnitIr], link_directives }
   │
   ▼  emit.wasm     (clif-to-wasm, one independent invocation per CGU)
EmitResult { object (.o) }
   │
   ▼  link.wasm     (libwild)
LinkResult { diagnostics, module (.wasm) }
```

Each program reads its typed input from `/in/input`, fetches referenced blobs from `/store/<digest>`, writes new blobs to `/store/<digest>`, and emits its result to `/out/result`. No stage reads host environment variables, clocks, or external network/filesystem paths outside that sandbox.

## Key Design Choices

### Procedural Macros as Sandboxed Programs
Procedural macros invoke `rustc`'s token/span bridge thousands of times per crate mid-expansion (for example, `serde_derive` performs ~1,800 bridge round-trips on a single test file). Re-entering `analyse.wasm` per macro call is prohibitively slow, and host callbacks break stage purity.

Instead, `analyse.wasm` embeds `wasmi` and executes compiled proc-macro `.wasm` artifacts in-process over the standard `proc_macro` bridge. Because `wasmi` does not natively execute the WebAssembly exception-handling proposal, a load-time pass lowers exception-handling instructions inside unwinding proc-macro modules before instantiation so macro `catch_unwind` works identically to native `rustc`. The interpreter runs simd128 and relaxed SIMD; a local patch of `wasmi_core` makes `i32x4.relaxed_dot_i8x16_i7x16_add_s` sum each lane exactly, so every relaxed instruction gives the deterministic profile's result, the one the runner's Wasmtime gives.

Under `sabi-run` a macro runs in Wasmtime instead, which is faster. The runner places a device at `/macro-host` in the program's file tree. `analyse.wasm` opens it, writes the macro module's digest and the environment, and then holds the same conversation over that descriptor. The module still imports nothing but `wasi_snapshot_preview1`, and where the device is not there, as in a browser, it runs the macro in `wasmi`. Both must give the same result for the same input. `SABI_MACRO_INTERP=1` makes the runner leave the device out.

### Host-Width Parity on `wasm32` (`rustc-hash` & `hashbrown`)
Running `rustc` on 32-bit WebAssembly exposes two subtle differences against 64-bit native `rustc` that leak into `.rmeta` byte order:
- `rustc-hash` mixes `usize`-width words differently on 32-bit vs 64-bit hosts; a local patch computes the 64-bit hash path on `wasm32`.
- `hashbrown` probes 8 slots per group on `wasm32` versus 16 slots (SSE2) on `x86_64`, changing hash-table iteration order in hygiene tables; a local patch selects 16-slot probing for the compiler's own `hashbrown` instances.

With both patches applied, `core`'s `.rmeta` matches native `rustc` byte-for-byte.

Both crates, and `wasmi_core` (above), are pinned in `upstreams.toml` by version and the sha256 of their `.crate` archive. Each pin's whole dependency closure is recorded beside it, as cargo writes it, in `upstream-locks/<name>.lock`. When an archive is not already in the cargo cache, `cargo xtask prepare rust` fetches it through a throwaway project that carries the recorded lock, with `cargo fetch --locked`, so a fresh `CARGO_HOME` downloads exactly the recorded packages and nothing else. After changing a crate pin, run `cargo xtask record upstream-locks`; `cargo xtask check locks` fails while a recorded lock no longer matches its pin.

### LLVM WebAssembly Unwind-Loop Codegen Gate
Official Rust toolchains can hit an LLVM WebAssembly backend miscompilation that hoists/sinks a pointer increment across an unwinding call inside `analyse.wasm`. The build pipeline runs an automated codegen gate over compiled unwinding objects to verify zero affected patterns before accepting a build.

### Reproducibility & Browser Compatibility
- **Two-root reproducibility:** All build scripts scrub checkout, target, sysroot, and registry paths so building the same commit from two separate directory paths, with a warm or a fresh `CARGO_HOME`, yields byte-identical `analyse.wasm`, `emit.wasm`, and `link.wasm` digests. The registry paths are listed after `cargo fetch` has unpacked every package a program builds. `cargo xtask verify repro` proves it: it rebuilds in two differently named checkouts, the second with a fresh `CARGO_HOME`, and fails on any differing byte or any host path in a program.
- **Minimal WASI surface:** Programs use a tight, audited subset of `wasi_snapshot_preview1` imports. The exact same `.wasm` artifacts run natively under Wasmtime and inside browser Web Workers backed by an in-memory WASI shim and IndexedDB/OPFS cache.

### Pausing a Compilation
`analyse.wasm` can return to its runner part of the way through a compilation and go on in a later call. It pauses at one of the two late callbacks of upstream's driver, after expansion or after analysis, or between them, with the crate's items checked and no body looked at. At a callback the callback answers "stop", and where upstream would then free the compiler, the global context and the session globals and close the diagnostics, the program keeps all of it on its heap. Nothing is on its stack, so the whole compilation is the program's memory and globals, which is the state a runner can keep or copy.

Going on enters the kept state again and runs upstream's own code from that callback. Three patches cut that code into functions without changing it (`patches/rust/0500-paused-compilation.patch`, `0501-resume-after-callback.patch`, `0502-pause-with-items-checked.patch`), so no step of the driver is written twice and a compilation that paused does what one that never paused does, in the same order. Diagnostics emitted before a pause stay where they were, and a crate with errors ends in upstream's own `abort_if_errors` after it goes on.

The program exports `rp_analyse_run_until` and `rp_analyse_resume_until` beside its `main`. The first runs `main` itself up to the pause, so the standard library's runtime is as a whole run has it. Setting `SABI_PAUSES` (for example `1,2`) in the runner's environment makes it take every `analyse` run in parts, never answer one from the run log, and fault with `Impure` when the result differs from the one the log holds for the whole run, so every verification command doubles as a check of the pause. The run log is where those faults are counted: the UI suite compares with native rustc, and a file that already differs from native stays in its row whatever the fault.

A result must not depend on where the compiler's allocations fall, since a compilation in parts allocates differently from a whole one. Upstream named the file it writes a long type to by the type's address (`patches/rust/0008-long-type-file-named-by-content.patch` names it by what the type prints as).

### Moving a Paused Compilation
A paused program is the state of its instance and its world, and the runner can keep both and give them to another instance. The state is what a library-set snapshot keeps: the pages of the memory that differ from a fresh instance's, the mutable globals, and the fuel burned. The world is what the program has made of the runner's side: the files it wrote, what each descriptor is open on and where it has reached, and how far the clock and the random bytes have run (`sabi_wasi::World`). The standard streams are the run's and stay with it.

Setting `SABI_PAUSES_FRESH` beside `SABI_PAUSES` makes the runner do that at every pause: it keeps the paused program, drops the instance and its store, and goes on in a fresh instance given what was kept. The `Impure` check of a run in parts then shows whether that is everything a paused program is. On Linux the kept memory is an image the kernel holds (an anonymous file in memory), mapped private and copy-on-write into every instance the program is given to, so giving costs a page fault for each page an instance touches. A run whose program is to be kept has its instance's memory made as such a file from the start, a shared mapping through the engine's hook for memories its host makes, so the file is the image and keeping copies nothing. That image is good only until the instance it was kept from is called again: the runner does not call a program while what was kept from it, or an instance mapped from it, is alive. An instance that was itself given an image is kept by writing its memory to a file of its own. Elsewhere the pages that differ from a fresh instance's are held by the runner and copied in.

### Tasks on a Paused Compilation
A task is one piece of work the analyse program does on its paused compilation, in an instance of its own. The runner keeps the paused program, gives what it kept to a fresh instance with the task's artifact at `/in/task`, and calls `rp_analyse_task`. The task looks at the compilation without going on with it, writes its answer where a run writes its result, and the instance is dropped. The compilation goes on in another instance, which no task touched. Each task is an artifact kind of its own, and so is its answer, so a new task never changes a kind. The first, `BodiesTask`, names every body of the crate.

Three rules hold for every task, so that an answer can be reused after the crate is edited:

- **An item is named by its def path hash** (`ItemName`), never by an index of one compilation. The name is the same in every compilation of the crate that has the item.
- **An answer is remembered under an opaque key**: a digest of the program, the pause, the task and the task's dependencies. Nothing reads the key apart.
- **The dependencies are recorded beside the answer**: a list of names, each with the digest of what the answer depended on. Today the list is one entry, the whole input of the run, so any edit to the crate gives every task a new key. A task that depends on less names less, and neither the key nor the record changes shape.

The record is a line of the run log (`"event":"task"`). The runner writes the log and never reads it back: an answer is found again in a file named by its key, and the result of a run in a file named by its program and input, both under `.remembered` in the store, so a lookup costs the same however much the store has run. Setting `SABI_PAUSE_TASK=bodies` beside `SABI_PAUSES` gives every paused program the task twice: the two answers must be one artifact, and the one remembered under the key, or the run faults with `Impure`. A task that faults has no answer; that is recorded (`"event":"task-fault"`) and does not fail the run.

### Lowering Units as Tasks
A compilation can pause a third time, once code generation has been started (pause 3). On the way there the backend splits the crate into units where upstream asks it for the crate's code, as it always does, and lowers none of them: the units are owed. Upstream's own code then runs on to the end of what it does inside the global context (the metadata is encoded, the linker is built), and the driver pauses before the context is left. No step of upstream's is restated or reordered; going on from the pause leaves the context and links, as upstream's driver does next.

Whoever goes on with the compilation says where the owed units come from:

- **Tasks lowered them.** The paused program leaves the names of the units it owes at `/out/units` (`Units`), and takes the list away again when it goes on. One `LowerUnitTask` for each name answers that unit's `UnitIr`, each in an instance of its own, several at once, on the cores of the run's build that are idle (below; a run alone has `SABI_TASK_THREADS` cores, 16 unless it says otherwise). The runner hands the run the lowered units as a `LoweredUnits` at `/in/units`, and the run lists them in its result. A crate of one unit is not given tasks: one unit gains nothing from an instance of its own.
- **Nobody did.** The run lowers its units itself before it leaves the global context, through the function the backend lowers them with (`sabi_analyse_lower::units::all`).

A lowering task that fails, or whose lowering emits a diagnostic, has no answer: the diagnostic would be lost with its instance. The run is then handed nothing and lowers every unit itself, so the plain compiler is the fallback for anything a task cannot carry.

Setting `SABI_PAUSES=2,3` takes every run through the third pause, and `SABI_PAUSE_TASK=units` beside it has tasks lower the units. The check is the one every run in parts has: the result must be the artifact the whole run gave, or the run faults with `Impure`. A run that took its units from tasks leaves a line in the run log (`"event":"units-by-tasks"`) with how many and how long it waited for them.

A unit is named by the name rustc's partitioning gives it, which holds within one compilation. Naming units so that they survive an edit belongs with the keys that follow what a task read.

### Results Written for Another Instance
What one instance of the compiler works out refers to things by where that instance holds them: a definition by its index, an allocation by the number it was given, a span by its place among the files read so far, a hygiene context by its position in a table. Another instance holds some of them elsewhere, even one that started from the same paused compilation, because definitions, allocations and foreign source files are made on demand, in the order the work happens to ask for them. `programs/analyse/driver/src/relocate` writes compiler values with every such reference as the thing's own name: a definition as its def path hash, a crate as its stable id, a span as its file and its place in that file, an expansion as its hash, a hygiene context as the chain of expansions that makes it, and an allocation as its content. The rules are those of upstream's cache of query results between compilations (`rustc_middle::query::on_disk_cache`), and upstream's own public helpers for hygiene and allocations do that part of the work; the cache itself is built into the dependency graph of an incremental session, which a paused compilation does not have. No patch was needed.

What is written so far is what checking a body works out (`CheckBodiesTask` answers a `CheckedBodies`): the body's types, the hidden types its borrow check settled, its MIR with drops elaborated, and its promoted constants, after the same steps upstream's analysis takes for each body. A body with an error is not written; the compiler refuses to encode the proof that an error was reported.

Whether another instance reads the same values is checked by tasks. Setting `SABI_PAUSE_TASK=checked` beside `SABI_PAUSES=1,2` has the runner, at the pause after expansion, list the crate's bodies, split them into at most 16 groups, and for each group run a `CheckBodiesTask` twice and a `CompareCheckedTask` once. The two checks must write the same bytes, as the answers of any task run twice must. The comparison is given what the first check wrote, reads all of it, then checks the same bodies itself and compares each value read with the value it worked out, by the compiler's stable hash: its own measure of "the same value in another session", taken over what things are named and never over where an instance holds them. A difference has no answer. The comparison's key names the checked bodies it read beside the run's input, so it is the first task whose answer depends on another task's.

A reader must hold the crate as the writer did, because a definition or an expansion of the crate is looked up by its name. Lowering a crate to HIR makes definitions (a lifetime the source left out) and expansions (the `?` operator's), and two expansions alike in everything, as those in one macro's repeated output are, are told apart only by the order they were made in. Upstream lowers an item when something first asks for it, and its analysis begins by asking for every item in the crate's order. So every task begins by lowering the crate with that same call, in its own instance: every task then holds the same definitions and expansions, and the ones the compilation has once it goes on to analysis. The paused compilation itself is kept as upstream has it at the pause, with nothing lowered. A compilation that is never analysed (`-Zno-analysis`) never lowers its crate, and what upstream does between expansion and analysis (writing the interface of an `sdylib`) reads the crate as it was parsed, which lowering takes away.

Limits that later work lifts: a span keeps its place in its file, so a value does not survive an edit earlier in the file; and an allocation is written by content, so two results that refer to one allocation each bring a copy of it.

A task that has no answer says why: it leaves the reason as text at `/out/fault`, with the end of what the paused compilation's standard error holds, and the runner puts it in the `task-fault` line of the run log. The standard error of an instance that holds a paused compilation is that compilation's own, kept for its result, so nothing a task writes there is seen.

### Bodies Checked by Tasks
A compilation can have its bodies checked and optimised by tasks, and take what they worked out. Setting `SABI_PAUSE_TASK=handed` beside `SABI_PAUSES=4,2` has the runner do so, in two waves, for every crate large enough to gain from it:

1. **The run pauses before it looks at any body** (pause 4). Its items are well-formed and coherent by then, which a task given a compilation paused after expansion works out again for itself before it reaches a body. Upstream type-checks the bodies inside the function that checks the items, so this pause is a cut of its own (`patches/rust/0502-pause-with-items-checked.patch`).
2. **The paused program says how large its crate is.** It leaves the number of definitions the crate has at `/out/size` (`CrateSize`). A crate is worth one group for every 350 definitions, at most 16, and no tasks at all when that would be fewer than 6. Of the groups it is worth, the runner gives it as many as there are cores for: the run's own and those idle in its build at that moment (below). With no core idle the run only pauses and goes on.
3. **First wave: each group is checked by one task.** A `CheckGroupTask` names its group and how many there are. The task splits the crate's bodies, in the order of the source, into groups of about equal weight, and checks its own: the types, the borrow check, the checks done with them, and the MIR as far as its drops elaborated. An item weighs what its HIR has of nodes, and its closures and constants go with it. Every task splits the bodies alike, so nothing lists them first. The tasks run side by side on threads, each in an instance given the kept program.
4. **The run is handed what they wrote** (`/in/checked-0`, `/in/checked-1`, and so on) and goes on through its analysis. Where upstream would type-check a body, borrow-check it, check its unsafety, its transmutes, its calls that unwind across a foreign boundary or its liveness, or build its MIR, the run takes the answer from what it was handed. The queries are replaced through upstream's own hook (`Config::override_queries`).
5. **The run pauses again after its analysis** (pause 2), **and a second wave optimises.** An `OptimiseGroupTask` builds the optimised MIR of its group, split as before. The run is handed that too (`/in/optimised-0`, and so on) and goes on to the crate's metadata and its code.

Naming the third pause too (`SABI_PAUSES=4,2,3`) has tasks lower the run's units there, as `SABI_PAUSE_TASK=units` has them do: a third wave, in the same run. A task forked there holds what the run holds, the bodies it was handed among it, so a unit is lowered from the same optimised MIR whichever instance lowers it. A crate too small for the first two waves still has its units lowered by tasks, when six cores or more are there to lower them on: a task that lowers a unit starts alone and takes about four times as long over it as the run does among the others, so on fewer cores the run is sooner done lowering them itself.

Optimising is a wave of its own because optimised MIR has the MIR of what it calls inlined. A task that optimised in the first wave would type-check, borrow-check and build the MIR of every body its own bodies call, which other tasks do too: on `regex_automata` each of sixteen tasks took over a second that way. By the second pause the run holds every body's MIR with drops elaborated, so a task optimises what its bodies call from that, and builds nothing a first-wave task built.

The plain compiler is what happens to anything a task did not carry. When any task of a wave has no answer the run is handed nothing of that wave, and does the work itself. And it does the work of a group itself in any of these cases.

- **The task said something.** A diagnostic, or a lint the source expects, went to the task's instance and is lost with it, so the run must say it itself.
- **The task holds a report back.** The compiler keeps a report of its own fault to its end, and makes it only when no error was reported. A task holding one writes nothing, so the run meets the fault itself and reports it.
- **What was written names a definition or an expansion the run does not have.** Checking a body can make one (the body a coroutine closure is given when it is called by value).
- **The compiler was told to skip checks of constants** (`-Zunleash-the-miri-inside-of-you`). It keeps which checks it skipped in its session and warns of them at its end, so a task's would be lost with its instance. Every task declines, and the run checks the constants itself.

A compilation that fails says what a whole run says. An error can name something by a number that depends on how much work came before it (`writing to alloc3 which is read-only`), and a run that takes its bodies from tasks does less work before it. So a run that was handed bodies and fails all the same is thrown away, and the runner runs the crate again whole (`whole-again` in the run log). A task without an answer most often met an error, which is why such a run is handed nothing: it goes on as a whole run does, and nothing is run twice.

A compiler that panics says what a whole run says too. Its report names the two queries it was deepest in and counts the rest (`... and 2 other queries`). On its way to the pause with the items checked, a run checks the items from the driver, outside the query a whole run checks them in, so the count is one less. A program whose compiler panics on its way there answers the runner with a status of its own (3, beside "finished" and "paused"), and the runner throws its result away and runs the crate whole, with the same line in the run log.

Three kinds of thing a compilation works out by the way, and no query of a body answers, are carried with the bodies.

- **Side effects of the type-check.** A constant written among types in a body (`Wrapper::<false>`) is given its type when the body is type-checked. And the compiler remembers each feature of the language that was used, to report the ones declared and never used.
- **What upstream works out from early MIR and reads later.** Whether a constant is plain enough to have its value without evaluation, what a constant's result may hold, what a coroutine keeps across its suspension points, and the calls the inliner's search for cycles reads are each worked out from MIR before its drops are elaborated. A run handed the later MIR without them builds the earlier MIR again to work them out, so they are handed with it.
- **Which allocations are one allocation.** MIR refers to allocations, and a compilation tells two allocations of the same bytes apart: the bytes are one allocation wherever a literal spells them, and two where two constants are evaluated to them. The crate's metadata lists each allocation its MIR refers to, once. Their numbers never matter; which references are to the same one does. So an allocation of memory is written as what it is (`programs/analyse/driver/src/made.rs`): the content every literal of it shares; or what made it and its place among what that made (a body's MIR in one of its forms, a constant evaluated to memory, a constant of the type system turned into a value), which a reader does again, or reads where it was handed that MIR, to come by the same allocation; or, failing both, its content. What made an allocation is the first thing done that it came out of, and something done inside something else finishes first, so every instance names it alike. It is noted as it is made, in front of upstream's providers for those queries, from the start of every run in parts.

The check is the one every run in parts has: the result must be the artifact the whole run gave, or the run faults with `Impure`. `SABI_HANDED_GROUPS=N` gives every crate N groups whatever its size, so that the crates too small to gain are checked too.

A task still starts an instance of its own, which is why a small crate gets no tasks. What the run does alone bounds what a large crate gains: reading, expanding and resolving the crate, checking its items, splitting its code into units and encoding its metadata.

### Crates Compiled Before Their Libraries Are Emitted
`sabi-pipe graph` builds a graph of crates, several at once. A crate is compiled as soon as every library it uses has compiled, while their units are still being emitted: a library's metadata is whole when its analysis ends, and nothing compiled against a library reads its objects. Analyse shows the compiler an empty file under the library's name and answers its read of the metadata from the store; emit lowers one unit. Only a link reads objects, so only a link waits for the libraries of its crate to be emitted.

A crate is always compiled against its libraries with no objects listed (`LibraryCode::Objects` with none), whether or not they have them by then. So its analyse input, and the key its result is remembered under, do not depend on how far its libraries had got, nor on their objects at all: a change to a library that leaves its metadata as it was leaves every crate that uses it compiled as it was. The link's input lists the objects, as it did.

Native rustc cannot start a program's crate this early, since it lowers and links in the process that analyses. Here a program's crate waits only at its link. A proc macro's program is built before the graph is, so nothing in the graph waits for one.

### One Pool of Cores for a Build
Everything a build runs holds one of its cores while it runs: a crate's analysis, each unit's emit, a link, and each task of a paused analysis (`crates/sabi-run/src/cores.rs`). `sabi-pipe graph --jobs N` has N of them, shared by every crate, so a build runs N programs at once however many crates are under way and however many tasks each has. A crate built alone has cores of its own.

Who waits for a core is served by priority, and among equals in the order they came. A link comes first: it is short and ends a crate. Then an analysis, which the crates that use this one wait for. Then an emit, which only a link waits for. Among runs of one kind, the crate with the longest chain of crates depending on it comes first. Nothing is taken from a program that is running.

**A wave is as wide as the idle cores.** A paused analysis takes the cores nobody is using and nobody waits for, and has one task to each, with its own core doing tasks too while the run has no use for it. Tasks repeat work: each warms up alone, and several of a wave optimise the same functions. On `regex_automata` three waves at full width make the analysis 1.86 times as fast for 2.7 times the cores' time. That is free on idle cores and a loss on busy ones, so a crate that pauses in a busy build gets a narrow wave or none, and one alone on the critical path gets the width its size is worth. A thread that has no task left gives its core back at once.

`--analyses N` bounds how many crates are under analysis at once, for a host short of memory: a program under analysis holds a whole compiler. It is the job count unless said, because fewer is slower where memory is not short. The crates that depend on nothing then wait in line while cores stand idle.

### Links Guided by a Fuel Profile
`sabi-run profile` counts, to the unit, the fuel each function of a module burns and how often it is entered, and the counts are the same on every machine. `--link-profile <file>` writes the entries as one word, and a build that passes it as `-C llvm-args=link.profile=<word>` has `link.wasm`'s inliner across units (`programs/link/fold`) take hot callees at their hot calls and leave calls in code that never ran. The idea, and the format's shape (a stable key for each function, its count kept as a number of bits), follow the profile of Anthropic's Rattle compiler.

- **A setting, not a contract field.** The plain layout gives one value one encoding, so `LinkInput` cannot gain an optional field without every stored link input changing. The profile is instead a setting of the link program, like its switches and limits: it is part of the crate's `Options`, which the link's input already names, so a module is never answered for a link that was given another profile, and a link that names none has the input, and gives the bytes, it had before. The cost is that the crate being linked is analysed and emitted again when its profile changes, as with any other `-C` flag.
- **Only choices.** A function is known by the FNV-1a hash of its name in the `name` section. One the profile does not list is decided as with no profile, and one it lists that the module does not have is passed over, so a profile that is stale, partial or of another program costs speed or size and never changes what the module does. A word that is not a profile at all fails the link.
- **Measure with the inliner off.** A function taken into its callers has no count of its own, so the module that is measured is built with `-C llvm-args=link.inline=off`.

On `rp_tree_large`, with a profile of 5 rounds and measured over more: 4.3% less processor time, 0.7% more module bytes and 0.45% more fuel. Fuel charges the moves of a spliced call's arguments and not what a call costs the machine, so it rises a little where the time falls. With `link.inline_hot_bytes=0 link.inline_hot_span_bits=0` the profile does little but keep copies out of cold code: 4.7% fewer bytes at the same fuel and time.

### Single-Version `main` & Promoted Nightlies
`main` always tracks one active Rust toolchain (`rust-toolchain.toml`) without multi-version `#[cfg]` clutter. The nightly workflow builds the three programs once from `main`, runs every gate on those files, and publishes them as a `nightly-YYYY-MM-DD` prerelease. A release is one of those nightlies: the promote workflow checks its SHA-256 sums and publishes the same files under a `v*` tag, without building anything again, and deploys the playground with them.
