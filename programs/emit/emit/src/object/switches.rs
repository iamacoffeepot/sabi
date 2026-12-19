//! The settings of this program's passes: the switches a unit turns off or on, and the limits it sets.
//!
//! A unit's `flags` hold Cranelift's shared settings by name and, beside them, this program's own settings, each
//! under a name that begins `emit.`, which no Cranelift setting does. There are two kinds:
//!
//! - A switch, `emit.<name>=off` or `emit.<name>=on`, turns one pass, or one separable part of a pass, off or on
//!   alone. A switch a unit does not name is as the list below says: on, unless its line ends in `off`.
//! - A limit, `emit.<name>=<number>`, sets one number a pass decides by (a size a callee may have, how much a
//!   caller may grow). A limit a unit does not name has the value in the list below.
//!
//! A unit that names none is compiled as every unit written before the settings existed.
//!
//! The flags are part of the unit, and the unit is this program's whole input, so an object is never answered for
//! a unit that asked for another setting. On a build a setting is written `-C llvm-args=emit.<name>=<value>`:
//! analyse copies each such word into the flags of every unit of the crate.
//!
//! To add a switch, add one line to the first list below and ask [`Switches::on`] where the pass or the part
//! runs. To add a limit, add one line to the second list and ask [`Switches::limit`] where the pass decides. A
//! setting that is in neither list refuses the unit, as does a value its kind does not take: a misspelt setting
//! must never leave its pass quietly as it was.

use super::EmitError;

/// What begins the name of a setting of this program among a unit's flags.
pub(super) const PREFIX: &str = "emit.";

/// The two values a switch takes.
const ON: &str = "on";
pub(super) const OFF: &str = "off";

/// Whether a switch is on in a unit that does not name it: yes, unless its line in the list ends in `off`.
macro_rules! on_unless_named {
    () => {
        true
    };
    (off) => {
        false
    };
}

macro_rules! switches {
    ($($(#[$doc:meta])* $switch:ident => $name:literal $($default:ident)?,)*) => {
        /// One pass, or one separable part of a pass, that a unit can turn off or on alone.
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub(super) enum Switch {
            $($(#[$doc])* $switch,)*
        }

        impl Switch {
            /// Every switch, in the order of the list.
            const ALL: &'static [Switch] = &[$(Switch::$switch,)*];

            /// The name a unit sets the switch by: the flag `emit.<name>=off` or `emit.<name>=on`.
            pub(super) const fn name(self) -> &'static str {
                match self {
                    $(Switch::$switch => $name,)*
                }
            }

            /// Whether the switch is on in a unit that does not name it.
            const fn on_unless_named(self) -> bool {
                match self {
                    $(Switch::$switch => on_unless_named!($($default)?),)*
                }
            }
        }
    };
}

macro_rules! limits {
    ($($(#[$doc:meta])* $limit:ident => $name:literal = $default:literal,)*) => {
        /// One number a pass decides by, that a unit can set.
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub(super) enum Limit {
            $($(#[$doc])* $limit,)*
        }

        impl Limit {
            /// Every limit, in the order of the list.
            const ALL: &'static [Limit] = &[$(Limit::$limit,)*];

            /// The name a unit sets the limit by: the flag `emit.<name>=<number>`.
            pub(super) const fn name(self) -> &'static str {
                match self {
                    $(Limit::$limit => $name,)*
                }
            }

            /// The limit's value in a unit that does not name it.
            pub(super) const fn unless_named(self) -> usize {
                match self {
                    $(Limit::$limit => $default,)*
                }
            }
        }
    };
}

switches! {
    /// Small callees of the same unit taken into their callers (`inline.rs`).
    Inline => "inline",
    /// A unit-local function that no body still calls after the inlining step, and whose address no data holds,
    /// compiled as one trap instead of through the steps (`function.rs`, `uncalled`): the linker drops it either
    /// way.
    DropUncalled => "drop_uncalled",
    /// A call of `memcmp` on a constant number of bytes that only decides equality, compared in wide pieces at
    /// the call (`wide_compare.rs`).
    WideCompare => "wide_compare",
    /// Confined frame slots made values (`promote.rs`): in each function, and in each callee before it is inlined.
    Promote => "promote",
    /// Promotion's split fields: fields of one slot that overlap become one piece, cut and joined. Off, such a slot
    /// stays in memory.
    PromoteSplit => "promote_split",
    /// Promotion's chunk copies: a load or store that only moves bytes cuts no piece. Off, it counts as a field.
    PromoteChunks => "promote_chunks",
    /// Promotion's bulk copies: a small `memcpy` or `memmove` at a slot becomes values. Off, it is a call that
    /// holds the slot's address.
    PromoteBulk => "promote_bulk",
    /// Promotion's carried addresses: a block parameter passed one same slot address on every edge is that
    /// address. Off, a slot whose address is passed to a block stays in memory.
    PromoteCarried => "promote_carried",
    /// Promotion's constant indices: an offset or a count that is a sum, product or shift of constants is a
    /// constant. Off, only an `iconst` is one.
    PromoteIndex => "promote_index",
    /// Promotion's repeat rounds, which reach a slot whose address was held in a slot that went. Off, one round.
    PromoteRounds => "promote_rounds",
    /// Promotion's whole words: a word that arrives whole from memory and that nothing narrower is loaded from is
    /// one piece. Off, it is cut at the fields written into it.
    PromoteWords => "promote_words",
    /// Promotion's never-returning calls: a slot whose address goes only to calls that never return is copied
    /// for each such call in the block that panics, so that the slot itself becomes values. Off, it stays in
    /// memory.
    PromoteDiverging => "promote_diverging",
    /// The never-returning calls' cold slots: a slot the function touches only in the blocks of those calls (the
    /// argument of a `panic!`) is copied too. Off unless named: over jaq it adds 0.68% to this program's work for
    /// 0.15% of the tree's instructions and 0.07% of jaq-json's.
    PromoteDivergingCold => "promote_diverging_cold" off,
    /// What keeps a private slot from promotion, rewritten right before it (`sroa/`): carried addresses, small
    /// fills and overhanging accesses, each a part below. Over the tree it is 2% of this program's time for 1.1%
    /// of the large program's fuel and 0.5% of its bytes.
    Sroa => "sroa",
    /// The slot pass's carried addresses: a block parameter that holds one slot address on every way to it, an edge
    /// of its own loop included, becomes a `stack_addr`. Off, a slot whose address a loop carries stays in memory.
    SroaCarried => "sroa_carried",
    /// The slot pass's fills: a `memset` of a constant byte over at most 64 constant bytes of a slot becomes stores.
    /// Off, it is a call that holds the slot's address.
    SroaFills => "sroa_fills",
    /// The slot pass's overhangs: a slot grows to the end of a plain access that starts inside it. Off, such a slot
    /// stays in memory.
    SroaOverhangs => "sroa_overhangs",
    /// Stores to the slots that stay in memory which no instruction can read, removed after the late load
    /// elimination (`sroa/dead.rs`). Over the tree it is 1.5% of this program's time for 0.05% of the large
    /// program's bytes and 0.01% of its fuel.
    SroaDeadStores => "sroa_dead_stores",
    /// Edge threading (`thread/`): an edge whose values decide a branch further on goes straight to where that
    /// branch would send it. It runs after promotion, which makes the values, and shares the verifier's run with
    /// the step after it.
    Thread => "thread",
    /// Promotion once more on a body edge threading rewrote: a slot whose address two paths passed through one
    /// join goes once the join is threaded apart. Off unless named: over jaq it adds 1.2% to this program's work
    /// and moves the tree's instructions by 0.01% and jaq's by none.
    ThreadPromote => "thread_promote" off,
    /// Constant folding of loads from unit-local read-only data before optimisation (`const_loads.rs`).
    ConstLoads => "const_loads",
    /// Redundant load elimination before the early bounds fold (`load_cse.rs`).
    LoadCseEarly => "load_cse_early",
    /// Redundant load elimination before the late bounds fold (`load_cse.rs`).
    LoadCseLate => "load_cse_late",
    /// The bounds fold's run before the mid-end (`bounds_fold.rs`).
    BoundsFoldEarly => "bounds_fold_early",
    /// Pre-promote splitting of `load.i128`/`store.i128` into `i64` pairs (`narrow_i128.rs`).
    NarrowI128Memory => "narrow_i128_memory",
    /// Pre-mid-end lowering of `i128` shifts, multiplies, and split ops into `i64` pairs (`narrow_i128.rs`).
    NarrowI128 => "narrow_i128",
    /// Diamond flattening (`diamonds.rs`), the run before the mid-end, which folds what the flattened branches
    /// decided into the code after them. It takes 0.05% off the tree's fuel and 0.01% off its module.
    DiamondsEarly => "diamonds_early",
    /// Cranelift's mid-end, the run between the two bounds folds.
    MidEndEarly => "mid_end_early",
    /// The bounds fold's run after the mid-end.
    BoundsFoldLate => "bounds_fold_late",
    /// The part of both bounds-fold runs that takes facts from the branch or the conditional trap a block lies
    /// behind (`bounds_fold/implied.rs`).
    BoundsFoldImplied => "bounds_fold_implied",
    /// Loops of a small known number of turns written out turn by turn (`unroll.rs`), between the first mid-end
    /// run and the second bounds fold. Over a build of jaq it adds 0.5% to this program's work for 1.05% of the
    /// tree's instructions.
    Unroll => "unroll",
    /// The part of `unroll` that gives a body it rewrote to Cranelift's mid-end again, so that each turn's
    /// arithmetic on its constant counter folds whether or not the second mid-end run is on. Off unless named: on
    /// the tree it retires 0.24% fewer instructions and takes 1.8% more cycles in a paired run, for 0.36% more of
    /// this program's work over a build of jaq.
    UnrollMidEnd => "unroll_mid_end" off,
    /// Loops recognised as nothing or as a fill (`loop_idiom.rs`).
    LoopIdiom => "loop_idiom",
    /// A fill before a loop that stores one unchanging value a turn at consecutive addresses for a counted number
    /// of turns (`counted_fill.rs`), after the loop idioms. It takes 1.4 to 1.8% off the tree's instructions and
    /// leaves jaq's as they are, for 0.1% of this program's work.
    CountedFill => "counted_fill",
    /// Lookup tables (`columns/`): a `br_table` or a ladder of tests whose arms only give constants to the block
    /// where they meet becomes a lookup of each constant by the key. It runs after the loop steps, on what the
    /// mid-end left; before the mid-end it found nothing more. A destination Rust marks unreachable is a row that
    /// holds anything when `lower_unreachable_edges` is on, which leaves the same branches out.
    Columns => "columns",
    /// Diamond flattening (`diamonds.rs`), the run after the lookup tables: a two-way branch whose sides only pick
    /// constants or values already computed for the block where they meet becomes a jump. With `columns`, it takes
    /// 0.05% off the tree's fuel and 0.16% off its module.
    DiamondsLate => "diamonds_late",
    /// Adjacent stores written as fewer and wider ones, and adjacent loads joined into one value loaded as that
    /// value (`slp/`), after the late load elimination and the dead-store sweep, with which it shares the
    /// verifier's run. Each kind is a part below. Over the tree it takes 0.73% off the large program's fuel and
    /// 1.27% off its module, for 1.5% of the time this program's steps take.
    Slp => "slp",
    /// The part of `slp` that takes a run of stores of constants: the constants of its wider pieces are stored.
    /// Alone it takes 0.38% off the tree's fuel and 0.52% off its module.
    SlpConstants => "slp_constants",
    /// The part of `slp` that takes a run of loads stored at once, a copy: wider loads and stores move it. Alone
    /// it takes 0.27% off the tree's fuel and 0.71% off its module.
    SlpCopies => "slp_copies",
    /// The part of `slp` that takes a run of stores of the parts one value was cut into: the value is stored. It
    /// takes 0.04% off the tree's fuel and 0.02% off its module.
    SlpSplit => "slp_split",
    /// The part of `slp` that takes two adjacent loads joined by an extension, a shift and a `bor`: one load. It
    /// takes 0.04% off the tree's fuel and 0.01% off its module.
    SlpJoined => "slp_joined",
    /// Loop rotation (`loop_opt/rotate.rs`): a loop tested at its head becomes a test before the loop and a loop
    /// tested at its foot, so that the top of the body runs on every entry and `carried_moved` can take loads from
    /// it. It runs after the last step that reads a loop tested at its head. Off unless named: with every part of
    /// `carried` on it adds 0.001% to the tree's fuel and 0.04% to its module, and without it those parts add
    /// 0.036% to the fuel. The lowered program runs one `if` and one `br` a turn whichever end the loop is tested
    /// at, so a rotation saves nothing by itself.
    Rotate => "rotate" off,
    /// Rotation of every loop of the shape. Off, only a loop whose body begins with a load that `carried_moved`
    /// then moves is rotated. Off unless named: it adds 0.70% to the tree's fuel and 0.64% to its module, for the
    /// copies of the headers and for the values each turn then passes to the body's first block.
    RotateEvery => "rotate_every" off,
    /// Loads taken out of loops (`loop_opt/carried.rs`), after rotation: each of its three ways is a part below.
    Carried => "carried",
    /// The part of `carried` that replaces a load the loop leaves alone by the value the code before the loop
    /// already holds of its bytes. It adds no instruction anywhere: 0.0014% off the tree's fuel and 72 bytes off
    /// its module.
    CarriedKnown => "carried_known",
    /// The part of `carried` that moves a load the loop leaves alone from the top of the header to the block
    /// before the loop. Off unless named: alone it adds 0.015% to the tree's fuel. A load in the loop is two
    /// instructions a turn and a moved one is three before the loop and one a turn, so the move pays from the
    /// fourth turn on, and the tree's loops mostly turn less.
    CarriedMoved => "carried_moved" off,
    /// The part of `carried` that makes a load at the top of the header, of bytes every path back to the header
    /// knows the value of, a parameter of the header. Off unless named: alone it adds 0.015% to the tree's fuel,
    /// and with `rotate` and the other parts on it takes 0.006% off.
    CarriedTurns => "carried_turns" off,
    /// Cranelift's mid-end, the run before the lowering, on the bodies a step rewrote since the first run. Off
    /// unless named: over a build of jaq it is 2.4% of this program's and the link's work, for 0.03% of the tree's
    /// instructions and none of jaq's.
    MidEndLate => "mid_end_late" off,
    /// The mid-end leaves alone a body it has run on and no step has rewritten since, so its second run takes only
    /// what the steps between the two changed. Off, each run takes every body.
    MidEndSkipSeen => "mid_end_skip_seen",
    /// Loads and conditional traps a loop repeats the same on every turn, moved to the block before it
    /// (`hoist.rs`). It runs after the last mid-end run. Off unless named: over a build of jaq it adds 2.3% to this
    /// program's work and moves no workload's instructions; it is worth 5 to 32% on three of the seam benchmarks.
    Hoist => "hoist" off,
    /// The part of `hoist` that moves loads no store or call in the loop can reach.
    HoistLoads => "hoist_loads",
    /// The part of `hoist` that moves conditional traps.
    HoistChecks => "hoist_checks",
    /// The part of `hoist_loads` that takes a load from a frame slot from any block every turn passes.
    HoistFrameLoads => "hoist_frame_loads",
    /// The part of `hoist_loads` that makes the other loads of a moved load's bytes its value.
    HoistMergeLoads => "hoist_merge_loads",
    /// The lowering's expression trees: single-use values left on the operand stack.
    LowerStackValues => "lower_stack_values",
    /// The lowering's shared locals for a block argument and the parameter it becomes.
    LowerCoalesce => "lower_coalesce",
    /// The lowering's `local.tee` for a `local.set` followed by a `local.get`.
    LowerTee => "lower_tee",
    /// The lowering's constant address offsets folded into a load's or store's `offset=`.
    LowerFoldOffsets => "lower_fold_offsets",
    /// The lowering leaves out a `br` to the code that follows it.
    LowerFallThrough => "lower_fall_through",
    /// The lowering writes no `else` for an else-arm with no code.
    LowerSkipEmptyElse => "lower_skip_empty_else",
    /// The lowering leaves out a `return` that is the function's last instruction.
    LowerTrailingReturn => "lower_trailing_return",
    /// The lowering lays out only the slots a live instruction names, and gives a frame only when one is left.
    LowerFrameByReference => "lower_frame_by_reference",
    /// The lowering keeps a function that calls nothing below the stack pointer without moving it.
    LowerLeafFrames => "lower_leaf_frames",
    /// The lowering writes a two-way branch whose taken edge is only a `br` as `br_if`. Off unless named: it saves
    /// size and costs the machine's instructions.
    LowerBranchIf => "lower_branch_if" off,
    /// The lowering writes the else-edge after the `if` when the then-arm ends in a `trap` or `return`. Off unless
    /// named: it saves size and costs the machine's instructions.
    LowerExitThenArm => "lower_exit_then_arm" off,
    /// The lowering points a `br_table` entry whose edge is only a `br` at that `br`'s label.
    LowerBrTableDirect => "lower_br_table_direct",
    /// The lowering writes a data symbol's address at each use instead of holding it in a local. Off unless named:
    /// it saves fuel alone, and the module is larger with it.
    LowerRematSymbols => "lower_remat_symbols" off,
    /// The lowering writes an `if` whose arms are both empty as a `drop` of its condition.
    LowerDropEmptyIf => "lower_drop_empty_if",
    /// The lowering writes a `memset` of a constant byte over at most 16 constant bytes as stores, not `memory.fill`.
    LowerSmallFills => "lower_small_fills",
    /// The lowering reads a frame slot that only copies of one read-only data object fill, and only loads read,
    /// from the data, and leaves the copies out.
    LowerConstSlots => "lower_const_slots",
    /// The lowering writes a `memset` of a byte not known over at most 16 constant bytes as stores of the byte
    /// repeated by a multiplication, not `memory.fill`.
    LowerSplatFills => "lower_splat_fills",
    /// The lowering writes a `memcpy` or `memmove` of a length not known as a test of the length: loads and stores
    /// for at most 16 bytes, `memory.copy` for more.
    LowerShortCopies => "lower_short_copies",
    /// With `lower_short_copies`, each site calls one helper the object defines, which the link folds across objects
    /// into one. Off, the short copy is written at each site. Off unless named: written at each site the copy is
    /// 1.09% of the tree's instructions and 0.3% of jaq's faster, for modules 2% larger.
    LowerShortCopiesHelper => "lower_short_copies_helper" off,
    /// The lowering writes a `memset` of a length not known as a call of one helper the object defines, which tests
    /// the length: stores for at most 16 bytes, `memory.fill` for more.
    LowerShortFills => "lower_short_fills" off,
    /// The lowering writes a load of read-only data the unit defines, at an address known when compiled, as the value
    /// it reads.
    LowerConstLoads => "lower_const_loads",
    /// The lowering leaves out every branch into a block Rust marks unreachable (`trap user1`): a `br_table` with
    /// two destinations left is one compare and branch.
    LowerUnreachableEdges => "lower_unreachable_edges",
    /// With `lower_unreachable_edges`, a table of three or four destinations left, all but one for one case each, is
    /// a chain of compares and branches. Off unless named: it moves the machine's instructions both ways, +0.29% tree,
    /// -0.12% jaq-bf, -0.05% jaq-json.
    LowerUnreachableChains => "lower_unreachable_chains" off,
    /// The lowering merges a block whose one incoming edge is a `jump` into the block that jumps, so that a value read
    /// once across the edge stays on the operand stack and a block parameter is its argument. Off unless named: it
    /// saves 0.8% of jaq's code and 3.4% of `emit`, but costs the tree 0.14% of the machine's instructions (cycles
    /// +0.24%, 7 of 7 rounds) and jaq-bf 1.4% of cycles at equal instructions.
    LowerMergeJumps => "lower_merge_jumps" off,
    /// The lowering lets a plain load move past other plain loads to its one use, so its value stays on the operand
    /// stack: 0.8% of jaq's module, instructions -0.02% tree, -0.07% jaq-bf.
    LowerLoadsPassLoads => "lower_loads_pass_loads",
    /// Cranelift's verifier on every body a step of this program rewrote, and on every callee copy the inliner
    /// cleans. Off, nothing is verified: a fault in a step is then no longer sure to be a refusal. The verifier
    /// changes no object.
    Verify => "verify",
    /// The verifier runs after each step that rewrote, so a refusal names the step. Off, a body is verified once,
    /// after the last step, when any step rewrote it, and the refusal names every step that did; the inliner's
    /// cleaning keeps its own check either way.
    VerifyEach => "verify_each",
    /// The guard on this program's own steps (`guard.rs`): a step does not run on a function over the budget the
    /// `guard_` limits set, and a step that fails, or leaves a function the check refuses, is undone and noted,
    /// and the function compiled without it. Off, there is no budget, and such a step refuses the function by
    /// name: for finding a fault in a pass.
    Guard => "guard",
}

limits! {
    /// The within-unit inliner (`inline/`): a callee of at most this many instructions outside cold blocks, as
    /// expanded and cleaned, is taken at any call that is not cold, when it also keeps to `inline_small_total`.
    InlineSmallHot => "inline_small_hot" = 192,
    /// The within-unit inliner: the most instructions in all that a callee taken at any call may have.
    InlineSmallTotal => "inline_small_total" = 448,
    /// The within-unit inliner: a callee of at most this many instructions outside cold blocks is taken at a call
    /// inside a loop of the caller, when it also keeps to `inline_loop_total`.
    InlineLoopHot => "inline_loop_hot" = 384,
    /// The within-unit inliner: the most instructions in all that a callee taken at a call in a loop may have.
    InlineLoopTotal => "inline_loop_total" = 960,
    /// The within-unit inliner: a body of more instructions than this, as read, is not cleaned, expanded or
    /// measured, unless it is a unit-local function with a single direct call.
    InlineRead => "inline_read" = 480,
    /// The within-unit inliner: a unit-local function with a single direct call, of at most this many instructions
    /// as read and as expanded, is read whatever `inline_read` says and taken at that call, when the call is not
    /// cold, outside the caller's growth bounds: the body moves and no copy is left. 0: no function is taken by
    /// this rule. Over a build of jaq, bodies above 2,000 were 8.4% of this program's work and earned no workload
    /// anything.
    InlineSingleCallTotal => "inline_single_call_total" = 2_000,
    /// The within-unit inliner: the most instructions outside cold blocks that one caller takes in, over all its
    /// calls.
    InlineGrowthHot => "inline_growth_hot" = 4_800,
    /// The within-unit inliner: the most instructions in all that one caller takes in, over all its calls.
    InlineGrowthTotal => "inline_growth_total" = 7_200,
    /// Edge threading: the most instructions copied onto one edge, from the blocks it no longer goes through.
    /// Two is where the gain stops growing: from 4 to 32 the tree's instructions rise again and the module grows.
    ThreadCopies => "thread_copies" = 2,
    /// Lookup tables (`columns/`): the most WebAssembly instructions a lookup may run above the branch it replaces,
    /// by the count of `columns/cost.rs`. From 2 a table whose rows all lead to one block is one test of the range,
    /// and from 4 a switch on constants is a lookup behind such a test. With every lookup taken the tree's module
    /// is 0.04% smaller and its program spends 0.10% more fuel: such a lookup has no indirect jump, and is more
    /// instructions than a `br_table` and one arm's constant.
    ColumnsExtra => "columns_extra" = 0,
    /// Diamond flattening (`diamonds.rs`): the most `select`s written for one branch, one for each parameter its
    /// two sides give different values that are not the truth values one and zero. At 0 a branch is flattened
    /// only when its sides differ in nothing or in truth values. A `select` is one instruction more than the side
    /// of the branch a run takes: at 1, in the run after the mid-end alone, the tree's module is 0.25% smaller and
    /// its program spends 0.12% more fuel.
    DiamondSelects => "diamond_selects" = 0,
    /// Unrolling (`unroll.rs`): the most turns a loop that is written out may make. The counted loops the tree's
    /// crates still hold above it are mostly of ten turns and six to nine instructions; at 16 they are written out,
    /// the tree's program spends the same fuel and its module is 21 bytes larger.
    UnrollTurns => "unroll_turns" = 8,
    /// Unrolling: the most instructions the turns of one loop may hold, its own instructions times its turns. The
    /// tree's program spends the same fuel at 256, which lets in loops of six turns and some thirty instructions
    /// and makes its module 360 bytes larger, and at 600, which lets in loops of four turns and a hundred
    /// instructions and more and makes it 7,738 bytes larger.
    UnrollSize => "unroll_size" = 128,
    /// Loop rotation (`loop_opt/rotate.rs`): the most instructions a header may hold before its branch for its
    /// loop to be rotated. Each is copied to the test before the loop.
    RotateHeader => "rotate_header" = 8,
    /// Counted fills (`counted_fill.rs`): the fewest turns a fill is called for. A fill is a call into the host,
    /// so a loop about to make fewer turns runs as it is.
    CountedFillTurns => "counted_fill_turns" = 16,
    /// The guard (`guard.rs`): this program's own steps do not run on a function of more instructions than this,
    /// counted as its table has them, removed ones among them. The three `guard_` limits are set seven to nine
    /// times above the largest function of the tree and its macro crate (34,043 instructions, 5,669 blocks, 2,324
    /// slots, over 232 units), so that they turn away only a body no person wrote.
    GuardInstructions => "guard_instructions" = 250_000,
    /// The guard: the most blocks of a function the steps run on.
    GuardBlocks => "guard_blocks" = 50_000,
    /// The guard: the most frame slots of a function the steps run on.
    GuardStackSlots => "guard_stack_slots" = 20_000,
}

/// The set holds one bit for each switch.
const _: () = assert!(Switch::ALL.len() <= u128::BITS as usize);

/// The settings of one unit: each switch on or off, each limit's value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Switches {
    /// One bit for each switch that is off, at the switch's place in the list.
    off: u128,
    /// Each limit's value, at the limit's place in the list.
    limits: [usize; Limit::ALL.len()],
}

impl Default for Switches {
    /// The settings of a unit that names none.
    fn default() -> Self {
        let mut settings = Self { off: 0, limits: [0; Limit::ALL.len()] };
        for &switch in Switch::ALL {
            settings.set(switch, switch.on_unless_named());
        }
        for &limit in Limit::ALL {
            settings.limits[limit as usize] = limit.unless_named();
        }
        settings
    }
}

impl Switches {
    /// Whether the switch is on in the unit.
    pub(super) const fn on(self, switch: Switch) -> bool {
        self.off & (1 << switch as u32) == 0
    }

    /// The limit's value in the unit.
    pub(super) const fn limit(self, limit: Limit) -> usize {
        self.limits[limit as usize]
    }

    fn set(&mut self, switch: Switch, on: bool) {
        let bit = 1 << switch as u32;
        match on {
            true => self.off &= !bit,
            false => self.off |= bit,
        }
    }
}

/// A unit's flags, told apart.
pub(super) struct Told<'unit> {
    /// Cranelift's shared settings, in the unit's order.
    pub(super) shared: Vec<(&'unit str, &'unit str)>,
    pub(super) switches: Switches,
}

/// Tells this program's settings from Cranelift's among a unit's flags, and reads the switches.
pub(super) fn tell(flags: &[(String, String)]) -> Result<Told<'_>, EmitError> {
    let mut told = Told { shared: Vec::new(), switches: Switches::default() };
    for (name, value) in flags {
        let Some(own) = name.strip_prefix(PREFIX) else {
            told.shared.push((name, value));
            continue;
        };
        let refused = |reason: String| EmitError::Setting { name: name.clone(), value: value.clone(), reason };
        let switch = Switch::ALL.iter().copied().find(|switch| switch.name() == own);
        let limit = Limit::ALL.iter().copied().find(|limit| limit.name() == own);
        match (switch, limit) {
            (Some(switch), _) => {
                let on = match value.as_str() {
                    ON => true,
                    OFF => false,
                    _ => return Err(refused(format!("a switch takes `{ON}` or `{OFF}`"))),
                };
                told.switches.set(switch, on);
            }
            (None, Some(limit)) => {
                let Ok(number) = value.parse::<usize>() else {
                    return Err(refused("a limit takes a whole number, written in decimal digits".to_owned()));
                };
                told.switches.limits[limit as usize] = number;
            }
            (None, None) => {
                return Err(refused(format!(
                    "this program has no setting of that name; its switches are {} and its limits are {}",
                    names(Switch::ALL.iter().map(|switch| switch.name())),
                    names(Limit::ALL.iter().map(|limit| limit.name()))
                )));
            }
        }
    }
    Ok(told)
}

/// Settings' names, for a refusal.
fn names(names: impl Iterator<Item = &'static str>) -> String {
    let quoted: Vec<String> = names.map(|name| format!("`{name}`")).collect();
    quoted.join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flags(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs.iter().map(|(name, value)| ((*name).to_owned(), (*value).to_owned())).collect()
    }

    /// Catches a switch that sets another pass than the one it names, or more than one: the leave-one-out table
    /// and a bisection would then blame the wrong pass. Both values, so a switch that is off unless named is
    /// reached by `on` as the others are by `off`.
    #[test]
    fn a_switch_sets_the_pass_it_names_and_no_other() {
        let unnamed = Switches::default();
        for &named in Switch::ALL {
            for (value, on) in [(OFF, false), (ON, true)] {
                let name = format!("{PREFIX}{}", named.name());
                let unit_flags = flags(&[(&name, value), ("opt_level", "speed_and_size")]);
                let told = tell(&unit_flags).unwrap();

                for &switch in Switch::ALL {
                    let expected = if switch == named {
                        on
                    } else {
                        unnamed.on(switch)
                    };
                    assert_eq!(told.switches.on(switch), expected, "{} with {name}={value}", switch.name());
                }
                assert_eq!(told.shared, [("opt_level", "speed_and_size")]);
            }
        }
    }

    /// Catches a limit that sets another number than the one it names, or leaves its own as it was: a frontier
    /// measured over the limits would then credit the wrong one.
    #[test]
    fn a_limit_sets_the_number_it_names_and_no_other() {
        let unnamed = Switches::default();
        for &named in Limit::ALL {
            let name = format!("{PREFIX}{}", named.name());
            let unit_flags = flags(&[(&name, "7")]);
            let told = tell(&unit_flags).unwrap();

            for &limit in Limit::ALL {
                let expected = if limit == named {
                    7
                } else {
                    unnamed.limit(limit)
                };
                assert_eq!(told.switches.limit(limit), expected, "{} with {name}=7", limit.name());
            }
            assert_eq!(told.switches.off, unnamed.off);
        }
    }

    /// Catches a setting that is quietly dropped: a misspelt name, a switch given a number or a limit given a
    /// word would leave the pass as it was in a unit that asked for something else, and nothing downstream could
    /// tell.
    #[test]
    fn a_setting_this_program_does_not_have_refuses_the_unit() {
        assert!(tell(&flags(&[("emit.inlin", "off")])).is_err());
        assert!(tell(&flags(&[("emit.inline", "1")])).is_err());
        assert!(tell(&flags(&[("emit.inline", "")])).is_err());
        assert!(tell(&flags(&[("emit.inline_small_hot", "off")])).is_err());
        assert!(tell(&flags(&[("emit.inline_small_hot", "-1")])).is_err());
        assert!(tell(&flags(&[("emit.inline_small_hot", "")])).is_err());
    }
}
