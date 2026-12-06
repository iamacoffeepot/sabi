//! The codegen backend the driver puts into the `make_codegen_backend` socket.

use std::any::Any;

use rustc_codegen_cranelift::CraneliftCodegenBackend;
use rustc_codegen_ssa::base::{allocator_kind_for_codegen, allocator_shim_contents};
use rustc_codegen_ssa::traits::CodegenBackend;
use rustc_codegen_ssa::{CompiledModules, CrateInfo, TargetConfig};
use rustc_hir::def_id::LOCAL_CRATE;
use rustc_metadata::EncodedMetadata;
use rustc_metadata::creader::MetadataLoaderDyn;
use rustc_middle::dep_graph::WorkProductMap;
use rustc_middle::mono::{CodegenUnitNameBuilder, MonoItemPartitions};
use rustc_middle::ty::TyCtxt;
use rustc_session::config::OutputFilenames;
#[cfg(not(rp_rust_before_1_100))]
use rustc_session::CodegenBackendInit;
use rustc_session::{IncrCompSession, Session};
#[cfg(rp_rust_before_1_100)]
use rustc_span::Symbol;

use wasm_rustc_contracts::UnitIr;

use crate::facts::CrateFacts;
use crate::module::RecordingModule;
use crate::{target_features, unit_ir, units};

/// The session a backend is made from and told the target in (the `make_codegen_backend` socket, `init`,
/// `target_config`): the early session from Rust 1.100, the session itself before it.
#[cfg(not(rp_rust_before_1_100))]
pub type BackendSession = rustc_session::EarlySession;
#[cfg(rp_rust_before_1_100)]
pub type BackendSession = Session;

/// Where the backend's results go. The driver implements this; nothing is written to disk.
pub trait Deliver {
    /// One lowered unit. Units arrive in ascending name order, the allocator shim's unit among them.
    fn unit(&self, unit: UnitIr);

    /// What the linker needs to know, once every unit has arrived. Upstream calls the backend's `link` only when
    /// `--emit` asks for `link` or `metadata` (`rustc_interface/src/queries.rs`, `Linker::link`), so for
    /// `--emit=obj` alone this is the last the backend hears of a crate that compiled.
    fn joined(&self, sess: &Session, crate_info: &CrateInfo);

    /// The crate's metadata and what the linker needs to know, once every unit has arrived.
    fn finish(&self, sess: &Session, crate_info: &CrateInfo, metadata: &EncodedMetadata);

    /// The loader rustc reads the libraries' metadata through (`CodegenBackend::metadata_loader`).
    fn metadata_loader(&self) -> Box<MetadataLoaderDyn>;
}

/// Lowers a crate to `UnitIr` artifacts.
///
/// Session setup (`init`, `target_config`, `target_cpu`) is upstream's Cranelift backend,
/// unchanged. Code generation runs every unit on the calling thread, one after another: there is
/// no worker pool and no job server, because the graph runs units of work, not this program.
pub struct LowerBackend<D> {
    upstream: CraneliftCodegenBackend,
    deliver: D,
}

impl<D: Deliver> LowerBackend<D> {
    pub fn new(deliver: D) -> LowerBackend<D> {
        LowerBackend { upstream: CraneliftCodegenBackend { config: Default::default() }, deliver }
    }
}

/// What `codegen_crate` hands to `join_codegen`.
struct LoweredCrate {
    /// Ascending by name.
    units: Vec<UnitIr>,
}

fn unit(tcx: TyCtxt<'_>, name: &str, module: &RecordingModule, facts: &CrateFacts) -> UnitIr {
    unit_ir::build(name, tcx.sess.opts.target_triple.tuple(), module, facts)
}

impl<D: Deliver> CodegenBackend for LowerBackend<D> {
    fn name(&self) -> &'static str {
        "analyse-lower"
    }

    fn metadata_loader(&self) -> Box<MetadataLoaderDyn> {
        self.deliver.metadata_loader()
    }

    #[cfg(not(rp_rust_before_1_100))]
    fn init(&mut self, sess: &BackendSession) -> CodegenBackendInit {
        self.upstream.init(sess)
    }

    /// Before Rust 1.100 a backend is initialised in place, and what 1.100's `CodegenBackendInit` holds is three
    /// methods of its own: Cranelift's answers, as from 1.100.
    #[cfg(rp_rust_before_1_100)]
    fn init(&self, sess: &Session) {
        self.upstream.init(sess)
    }

    #[cfg(rp_rust_before_1_100)]
    fn replaced_intrinsics(&self) -> Vec<Symbol> {
        self.upstream.replaced_intrinsics()
    }

    #[cfg(rp_rust_before_1_100)]
    fn fallback_intrinsics(&self) -> Vec<Symbol> {
        self.upstream.fallback_intrinsics()
    }

    #[cfg(rp_rust_before_1_100)]
    fn thin_lto_supported(&self) -> bool {
        self.upstream.thin_lto_supported()
    }

    fn target_config(&self, sess: &BackendSession) -> TargetConfig {
        let mut config = self.upstream.target_config(sess);
        target_features::follow_wasm_target(sess, &mut config);
        config
    }

    fn has_mnemonic(&self, sess: &Session, mnemonic: &str) -> bool {
        self.upstream.has_mnemonic(sess, mnemonic)
    }

    fn target_cpu(&self, sess: &Session) -> String {
        self.upstream.target_cpu(sess)
    }

    fn codegen_crate<'tcx>(&self, tcx: TyCtxt<'tcx>) -> Box<dyn Any> {
        let cgu_name_builder = &mut CodegenUnitNameBuilder::new(tcx);

        // Run the monomorphization collector and partition the collected items into
        // codegen units.
        let MonoItemPartitions { codegen_units, .. } = tcx.collect_and_partition_mono_items(());

        let facts = CrateFacts::of(tcx);
        let mut units = Vec::new();

        // Codegen an allocator shim, if necessary.
        if let Some(kind) = allocator_kind_for_codegen(tcx) {
            let name = cgu_name_builder
                .build_cgu_name(LOCAL_CRATE, &["crate"], Some("allocator"))
                .to_string();
            let module = tcx.sess.time("write_allocator_module", || {
                units::lower_allocator(tcx, &allocator_shim_contents(tcx, kind))
            });
            units.push(unit(tcx, &name, &module, &facts));
        }

        for cgu in codegen_units {
            let dep_node = cgu.codegen_dep_node(tcx);
            let (module, _) = tcx.dep_graph.with_task(
                dep_node,
                tcx,
                || units::lower_unit(tcx, cgu.name()),
                None,
            );
            // A post-monomorphization error makes the unit's IR meaningless.
            tcx.dcx().abort_if_errors();

            units.push(unit(tcx, cgu.name().as_str(), &module, &facts));
        }

        units.sort_by(|left, right| left.name.cmp(&right.name));
        Box::new(LoweredCrate { units })
    }

    fn join_codegen(
        &self,
        ongoing_codegen: Box<dyn Any>,
        sess: &Session,
        _incr_comp_session: Option<&IncrCompSession>,
        _outputs: &OutputFilenames,
        crate_info: &CrateInfo,
    ) -> (CompiledModules, WorkProductMap) {
        let lowered = ongoing_codegen
            .downcast::<LoweredCrate>()
            .expect("`join_codegen` is given what `codegen_crate` returned");
        for unit in lowered.units {
            self.deliver.unit(unit);
        }
        self.deliver.joined(sess, crate_info);

        // The units have left through `deliver`; there are no object files for the session.
        (CompiledModules { modules: vec![], allocator_module: None }, WorkProductMap::default())
    }

    /// No linker and no archive: metadata and link facts go to the driver and nothing is started.
    fn link(
        &self,
        sess: &Session,
        _compiled_modules: CompiledModules,
        crate_info: CrateInfo,
        metadata: EncodedMetadata,
        _outputs: &OutputFilenames,
    ) {
        self.deliver.finish(sess, &crate_info, &metadata);
    }
}
