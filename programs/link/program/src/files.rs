//! The file system the linker sees: a fixed set of named inputs held in memory, and one output.
//!
//! This plugs into the socket Wild already has (`libwild::FileSystem`), so the linker never opens
//! a host path and no patch to Wild is needed. Every name here is one this program made up
//! (`unit.0.o`, `libcore-….rlib`), which is also what keeps host paths out of diagnostics.

use libwild::FileSystem;
use libwild::FileType;
use libwild::InputFileData;
use libwild::OutputFileData;
use libwild::OutputOptions;
use libwild::error::Error;
use libwild::error::Result;
use std::collections::BTreeMap;
use std::fs::File;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;

/// The inputs by name, and the place the finished output is left.
#[derive(Clone, Default)]
pub struct ArtifactFiles {
    inputs: Arc<BTreeMap<PathBuf, Arc<[u8]>>>,
    finished_output: Arc<Mutex<Vec<Vec<u8>>>>,
}

impl ArtifactFiles {
    pub fn new(inputs: BTreeMap<PathBuf, Arc<[u8]>>) -> Self {
        Self { inputs: Arc::new(inputs), finished_output: Arc::default() }
    }

    /// The outputs the linker finished writing, in order. A successful link leaves exactly one.
    pub fn take_finished_outputs(&self) -> Vec<Vec<u8>> {
        std::mem::take(&mut *self.finished_output.lock().unwrap_or_else(std::sync::PoisonError::into_inner))
    }
}

#[derive(Debug)]
pub struct ArtifactInput(Arc<[u8]>);

impl InputFileData for ArtifactInput {
    fn bytes(&self) -> &[u8] {
        &self.0
    }
}

pub struct ArtifactOutput {
    bytes: Vec<u8>,
    finished_output: Arc<Mutex<Vec<Vec<u8>>>>,
}

impl OutputFileData for ArtifactOutput {
    fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    fn bytes_mut(&mut self) -> &mut [u8] {
        &mut self.bytes
    }

    fn finish_writing(&mut self) -> Result {
        let bytes = std::mem::take(&mut self.bytes);
        self.finished_output.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(bytes);
        Ok(())
    }
}

impl FileSystem for ArtifactFiles {
    type Input = ArtifactInput;
    type Output = ArtifactOutput;

    fn open_input(&self, path: &Path, _prepopulate_maps: bool) -> Result<(Self::Input, Option<Arc<File>>)> {
        let bytes = self
            .inputs
            .get(path)
            .ok_or_else(|| Error::with_message(format!("no input named `{}`", path.display())))?;
        Ok((ArtifactInput(Arc::clone(bytes)), None))
    }

    fn file_type(&self, path: &Path) -> Result<FileType> {
        if self.inputs.contains_key(path) {
            Ok(FileType::File)
        } else {
            Err(Error::with_message(format!("no input named `{}`", path.display())))
        }
    }

    fn canonicalize(&self, path: &Path) -> Result<PathBuf> {
        Ok(path.to_path_buf())
    }

    fn create_output(&self, _path: Arc<Path>, options: OutputOptions) -> Result<Self::Output> {
        let size = usize::try_from(options.size)
            .map_err(|_| Error::with_message("the module is too large for this program's address space"))?;
        Ok(ArtifactOutput { bytes: vec![0; size], finished_output: Arc::clone(&self.finished_output) })
    }

    fn write_auxiliary(&self, path: &Path, _bytes: &[u8]) -> Result {
        // Nothing this program asks the linker for writes a second file (a map, a dependency file).
        // A user `-C link-arg` that does is refused instead of silently dropped.
        Err(Error::with_message(format!(
            "the linker tried to write `{}`, and a link has no output but its module",
            path.display()
        )))
    }
}
