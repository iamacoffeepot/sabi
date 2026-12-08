//! The codegen backend the driver puts into the `make_codegen_backend` socket.

use std::any::Any;

#[cfg(not(rp_rust_before_1_100))]
use rustc_codegen_cranelift::BackendConfig;
use rustc_codegen_cranelift::CraneliftCodegenBackend;
use rustc_codegen_ssa::traits::CodegenBackend;
use rustc_codegen_ssa::{CompiledModules, CrateInfo, TargetConfig};
use rustc_metadata::EncodedMetadata;
use rustc_metadata::creader::MetadataLoaderDyn;
use rustc_middle::dep_graph::WorkProductMap;
use rustc_middle::ty::TyCtxt;
use rustc_session::config::OutputFilenames;
#[cfg(not(rp_rust_before_1_100))]
use rustc_session::CodegenBackendInit;
use rustc_session::{IncrCompSession, Session};
#[cfg(rp_rust_before_1_100)]
use rustc_span::Symbol;

use wasm_rustc_contracts::UnitIr;

#[cfg(not(rp_rust_before_1_100))]
use crate::program_settings;
use crate::{target_features, units};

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

    /// Asked once the crate is split into units, where the backend would lower them: whether the lowering is left
    /// to whoever goes on with the compilation. The backend then hands back no unit.
    fn units_left_to_others(&self) -> bool;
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

impl<D: Deliver> CodegenBackend for LowerBackend<D> {
    fn name(&self) -> &'static str {
        "analyse-lower"
    }

    fn metadata_loader(&self) -> Box<MetadataLoaderDyn> {
        self.deliver.metadata_loader()
    }

    /// Upstream's `init` reads every word of `-C llvm-args` as an option of its own, and refuses the rest, unless
    /// its configuration is already made. It is made here from the words that are upstream's, so that the words
    /// that are settings of the emit and link programs (`program_settings.rs`) are accepted; a malformed one of
    /// those is refused here, for every kind of compilation, as upstream refuses a word it does not know.
    #[cfg(not(rp_rust_before_1_100))]
    fn init(&mut self, sess: &BackendSession) -> CodegenBackendInit {
        let words =
            program_settings::read(&sess.opts.cg.llvm_args).unwrap_or_else(|refusal| sess.dcx().fatal(refusal));
        let config = BackendConfig::from_opts(&words.upstream).unwrap_or_else(|refusal| sess.dcx().fatal(refusal));
        self.upstream.config = Some(config);

        self.upstream.init(sess)
    }

    /// Before Rust 1.100 a backend is initialised in place, and what 1.100's `CodegenBackendInit` holds is three
    /// methods of its own: Cranelift's answers, as from 1.100. Upstream reads every word of `-C llvm-args` there, so
    /// a setting of the emit or link program is refused as a word it does not know.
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
        // Run the monomorphization collector and partition the collected items into
        // codegen units.
        tcx.collect_and_partition_mono_items(());
        if self.deliver.units_left_to_others() {
            return Box::new(LoweredCrate { units: Vec::new() });
        }

        Box::new(LoweredCrate { units: units::all(tcx) })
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
