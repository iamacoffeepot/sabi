//! A compilation paused at one of upstream's callbacks and continued later, when the compiler is built as a
//! program (`--cfg rp_fills`).
//!
//! Upstream's driver asks its callbacks, after expansion and after analysis, whether to go on, and ends the
//! compilation when one says stop: the global context is finished and freed, the diagnostics are closed, and the
//! compiler and the session globals are dropped. A driver that means to go on later calls [`request`] before its
//! callback says stop. Each of upstream's endings then keeps what it would free and skips what closes the
//! compilation (`run_in_thread_with_globals`, `interface::run_compiler`, `passes::create_and_enter_global_ctxt`),
//! so the program returns to its caller with nothing on its stack and the whole compilation in its memory.
//! [`resume`] continues it, and [`enter`] looks at it without continuing it.
//!
//! Everything a compilation keeps is on the heap from the start, paused or not, because a pause is asked for long
//! after the storage is made. A compilation that never pauses frees it where upstream does.
//!
//! One compilation is kept at a time: a program is one compilation.

use std::panic::{self, AssertUnwindSafe};
use std::ptr;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};

use rustc_data_structures::sync::WorkerLocal;
use rustc_middle::arena::Arena;
use rustc_middle::ty::{GlobalCtxt, TyCtxt};
use rustc_span::SessionGlobals;

use crate::interface::{self, Compiler};
use crate::passes;

/// Whether the compilation is paused: asked to be kept, and not yet continued.
static PAUSED: AtomicBool = AtomicBool::new(false);

/// The paused compilation's session globals.
static GLOBALS: AtomicPtr<SessionGlobals> = AtomicPtr::new(ptr::null_mut());

/// The paused compilation's compiler: its session and its backend.
static COMPILER: AtomicPtr<Compiler> = AtomicPtr::new(ptr::null_mut());

/// The cell the paused compilation's global context lives in, and its two arenas, each with its lifetime erased.
static CONTEXT_CELL: AtomicPtr<()> = AtomicPtr::new(ptr::null_mut());
static ARENA: AtomicPtr<()> = AtomicPtr::new(ptr::null_mut());
static HIR_ARENA: AtomicPtr<()> = AtomicPtr::new(ptr::null_mut());

/// Asks that the compilation be kept when the callback that calls this says stop.
///
/// The caller answers for one thing upstream's endings do not check: the session has no incremental directory.
/// The global context refers to the incremental session, which upstream hands on by value and nothing here keeps.
///
/// Errors emitted so far do not matter: the diagnostics stay open, and the compilation meets upstream's next
/// `abort_if_errors` when it goes on, as one that never paused meets it.
pub fn request() {
    PAUSED.store(true, Ordering::Relaxed);
}

/// Whether the compilation is paused.
pub fn is_paused() -> bool {
    PAUSED.load(Ordering::Relaxed)
}

/// Whether the checks of the crate's items are done: the compilation paused with them done, and the analysis it
/// goes on to does not do them again (`passes::run_required_analyses`, hole 0502).
static ITEMS_CHECKED: AtomicBool = AtomicBool::new(false);

/// Says that the checks of the crate's items are done (`passes::check_items`).
pub fn note_items_checked() {
    ITEMS_CHECKED.store(true, Ordering::Relaxed);
}

/// Whether the checks of the crate's items are done already.
pub(crate) fn items_are_checked() -> bool {
    ITEMS_CHECKED.load(Ordering::Relaxed)
}

/// Keeps the session globals of a paused compilation, and frees those of one that ended.
pub(crate) fn keep_session_globals(globals: Box<SessionGlobals>) {
    if is_paused() {
        GLOBALS.store(Box::into_raw(globals), Ordering::Relaxed);
    }
}

/// Keeps the compiler of a paused compilation.
pub(crate) fn keep_compiler(compiler: Box<Compiler>) {
    COMPILER.store(Box::into_raw(compiler), Ordering::Relaxed);
}

/// Where a global context and its arenas live: on the heap, owned by nothing the borrow checker follows, so that
/// [`Storage::settle`] can keep them past the function that made them.
pub(crate) struct Storage<'tcx> {
    context: *mut OnceLock<GlobalCtxt<'tcx>>,
    arena: *mut WorkerLocal<Arena<'tcx>>,
    hir_arena: *mut WorkerLocal<rustc_hir::Arena<'tcx>>,
}

impl<'tcx> Storage<'tcx> {
    pub(crate) fn new(
        context: OnceLock<GlobalCtxt<'tcx>>,
        arena: WorkerLocal<Arena<'tcx>>,
        hir_arena: WorkerLocal<rustc_hir::Arena<'tcx>>,
    ) -> Self {
        Self {
            context: Box::into_raw(Box::new(context)),
            arena: Box::into_raw(Box::new(arena)),
            hir_arena: Box::into_raw(Box::new(hir_arena)),
        }
    }

    /// The three, borrowed for as long as the context's own lifetime.
    pub(crate) fn parts(
        &self,
    ) -> (
        &'tcx OnceLock<GlobalCtxt<'tcx>>,
        &'tcx WorkerLocal<Arena<'tcx>>,
        &'tcx WorkerLocal<rustc_hir::Arena<'tcx>>,
    ) {
        // SAFETY: each points at a live box made in `new`. The only place they are freed is `settle`, which takes
        // `self`, and its one caller calls it after the last use of these borrows.
        unsafe { (&*self.context, &*self.arena, &*self.hir_arena) }
    }

    /// Ends the storage as its compilation ended: kept when it paused, and freed, in the order upstream's locals
    /// are dropped, when it did not.
    pub(crate) fn settle(self, has_incremental_session: bool) {
        if is_paused() {
            assert!(!has_incremental_session, "a compilation with an incremental session cannot be paused");
            CONTEXT_CELL.store(self.context.cast(), Ordering::Relaxed);
            ARENA.store(self.arena.cast(), Ordering::Relaxed);
            HIR_ARENA.store(self.hir_arena.cast(), Ordering::Relaxed);
            return;
        }
        // SAFETY: each was made by `Box::into_raw` in `new` and is freed once, here.
        unsafe {
            drop(Box::from_raw(self.hir_arena));
            drop(Box::from_raw(self.arena));
            drop(Box::from_raw(self.context));
        }
    }
}

/// The paused compilation's compiler.
fn compiler() -> &'static Compiler {
    let compiler = COMPILER.load(Ordering::Relaxed);
    assert!(!compiler.is_null(), "no compilation is paused");
    // SAFETY: stored by `keep_compiler` from a box that is freed only by `resume`, which clears the pointer first.
    unsafe { &*compiler }
}

/// The paused compilation's session globals.
fn globals() -> &'static SessionGlobals {
    let globals = GLOBALS.load(Ordering::Relaxed);
    assert!(!globals.is_null(), "no compilation is paused");
    // SAFETY: stored by `keep_session_globals` from a box that is freed only by `resume`, which clears the pointer
    // first.
    unsafe { &*globals }
}

/// The paused compilation's global context.
fn context() -> &'static GlobalCtxt<'static> {
    let cell = CONTEXT_CELL.load(Ordering::Relaxed);
    assert!(!cell.is_null(), "no compilation is paused inside a global context");
    // SAFETY: stored by `Storage::settle` from a live box of this type, its lifetime aside, which is freed only by
    // `free_context`, and that clears the pointer first. The lifetime the context was made with is the one borrow
    // shared by everything it refers to (the compiler's session and the two arenas), all of which are kept as long
    // as it is, so `'static` names no borrow that ends before the context does.
    let cell = unsafe { &*cell.cast::<OnceLock<GlobalCtxt<'static>>>() };
    cell.get().expect("a compilation paused inside a global context has made it")
}

/// Frees the global context of a compilation that went on to its end, and its arenas, in the order upstream's
/// locals are dropped when `passes::create_and_enter_global_ctxt` returns.
fn free_context() {
    let hir_arena = HIR_ARENA.swap(ptr::null_mut(), Ordering::Relaxed);
    let arena = ARENA.swap(ptr::null_mut(), Ordering::Relaxed);
    let cell = CONTEXT_CELL.swap(ptr::null_mut(), Ordering::Relaxed);
    // SAFETY: stored by `Storage::settle` from boxes of these types, lifetimes aside, and cleared above so that
    // each is freed once and nothing enters the context again.
    unsafe {
        drop(Box::from_raw(hir_arena.cast::<WorkerLocal<rustc_hir::Arena<'static>>>()));
        drop(Box::from_raw(arena.cast::<WorkerLocal<Arena<'static>>>()));
        drop(Box::from_raw(cell.cast::<OnceLock<GlobalCtxt<'static>>>()));
    }
}

/// Looks at the paused compilation: runs `f` inside its session globals and its global context, and leaves it
/// paused.
pub fn enter<R>(f: impl for<'tcx> FnOnce(&'tcx Compiler, TyCtxt<'tcx>) -> R) -> R {
    let compiler = compiler();
    rustc_span::set_session_globals_then(globals(), || context().enter(|tcx| f(compiler, tcx)))
}

/// Continues the paused compilation with `body`, which stands where the closure given to
/// `interface::run_compiler` stood, and ends it as that function ends one, unless `body` paused it again.
pub fn resume<R>(body: impl FnOnce(&'static Compiler) -> R) -> R {
    let compiler = compiler();
    let globals = globals();
    PAUSED.store(false, Ordering::Relaxed);

    let ended = rustc_span::set_session_globals_then(globals, || {
        let res = panic::catch_unwind(AssertUnwindSafe(|| body(compiler)));
        if is_paused() {
            return res;
        }

        let res = panic::catch_unwind(AssertUnwindSafe(|| interface::finish(&compiler.sess, res)));
        let compiler = COMPILER.swap(ptr::null_mut(), Ordering::Relaxed);
        // SAFETY: stored by `keep_compiler` from `Box::into_raw`, and cleared above so it is freed once.
        drop(unsafe { Box::from_raw(compiler) });
        res
    });

    if !is_paused() {
        let globals = GLOBALS.swap(ptr::null_mut(), Ordering::Relaxed);
        // SAFETY: stored by `keep_session_globals` from `Box::into_raw`, cleared above so it is freed once, and no
        // longer set as the thread's session globals.
        drop(unsafe { Box::from_raw(globals) });
    }
    match ended {
        Ok(result) => result,
        Err(payload) => panic::resume_unwind(payload),
    }
}

/// Continues the paused compilation inside its global context with `f`, which stands where the closure given to
/// `passes::create_and_enter_global_ctxt` stood, and leaves the context as that function leaves one, unless `f`
/// paused the compilation again. For use inside [`resume`]'s body, which has set the session globals.
pub fn enter_to_end<T>(f: impl for<'tcx> FnOnce(TyCtxt<'tcx>) -> T) -> T {
    let result = context().enter(|tcx| passes::leave(tcx, panic::catch_unwind(AssertUnwindSafe(|| f(tcx)))));
    if !is_paused() {
        free_context();
    }
    result
}
