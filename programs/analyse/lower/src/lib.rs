//! The back of the analyse-and-lower program.
//!
//! A codegen backend that stops at Cranelift IR. It reuses upstream's Cranelift backend for every
//! step from MIR down to IR, and hands that backend a `cranelift_module::Module` of its own that
//! records functions, data objects and symbols in place of compiling them. Each codegen unit
//! becomes one `UnitIr` artifact, as team harness's `sabi-contracts` types. No machine code is produced
//! and no program is started.

#![feature(rustc_private)]

extern crate rustc_ast;
extern crate rustc_codegen_ssa;
extern crate rustc_hir;
extern crate rustc_metadata;
extern crate rustc_middle;
extern crate rustc_session;
extern crate rustc_span;
extern crate rustc_structures;

pub mod aliases;
pub mod assembly;
pub mod backend;
pub mod exports;
pub mod facts;
pub mod locations;
pub mod module;
pub mod program_settings;
pub mod target;
pub mod target_features;
pub mod unit_ir;
pub mod units;

pub use backend::{Deliver, LowerBackend};
