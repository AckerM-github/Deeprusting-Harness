//! Loading and assembling a preset from its layers.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use drust_kernel::{
    assemble, Assembly, Bundle, BundleError, Kernel, KernelError, Mounted, PluginKind,
    Registry as FactoryRegistry,
};
use drust_tools::{Registry, ToolSpecView};

use crate::error::PresetError;
use crate::host::{HostPlugin, ToolHost, HOST_PLUGIN_ID};

/// The standard preset, compiled into the binary.
const STANDARD_PRESET: &str = include_str!("../../../presets/standard.toml");

/// The minimal preset, compiled into the binary.
const MINIMAL_PRESET: &str = include_str!("../../../presets/minimal.toml");

const BUILTIN_NAMES: &[&str] = &["standard", "minimal"];

/// Names of the presets compiled into the binary, in product order.
pub fn builtin_names() -> &'static [&'static str] {
    BUILTIN_NAMES
}

/// Everything [`load`] needs, bundled for hosts that pass loading options
/// around.
#[derive(Debug, Clone, Default)]
pub struct PresetOptions {
    /// Directory that may contain `presets/<name>.toml` and `plugins.toml`.
    pub data_dir: Option<PathBuf>,
    /// Built-in preset name.
    pub name: String,
}

impl PresetOptions {
    /// Options for the named built-in preset, with no user layer.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            data_dir: None,
            name: name.into(),
        }
    }

    /// Set the directory user layers are read from.
    pub fn with_data_dir(mut self, data_dir: impl Into<PathBuf>) -> Self {
        self.data_dir = Some(data_dir.into());
        self
    }
}

/// A kernel assembled from a preset, plus the tool registry its plugins filled.
#[derive(Debug)]
pub struct Preset {
    kernel: Kernel,
    host: Arc<ToolHost>,
}

impl Preset {
    /// Ids of the preset's plugins in the order they were applied.
    ///
    /// The internal host plugin is not a preset row and is omitted, so this is
    /// exactly the set of ids the bundle composed.
    pub fn ids(&self) -> Vec<&'static str> {
        self.kernel
            .applied()
            .iter()
            .copied()
            .filter(|id| *id != HOST_PLUGIN_ID)
            .collect()
    }

    /// The assembled tool registry.
    ///
    /// The returned registry is a snapshot: later [`ToolHost`] mutations are
    /// not reflected in it, and mutating it does not affect the preset.
    pub fn tools(&self) -> Registry {
        self.host.registry().clone()
    }

    /// Tool specs of every registered tool, sorted by tool name.
    pub fn tool_specs(&self) -> Vec<ToolSpecView> {
        self.host.registry().specs()
    }

    /// The running kernel.
    pub fn kernel(&self) -> &Kernel {
        &self.kernel
    }
}

/// Load a preset and assemble it into a kernel.
///
/// Layers are folded from broadest to narrowest, exactly as the kernel bundle
/// model documents:
///
/// 1. the built-in preset named `name` ([`builtin_names`]); an unknown name
///    fails with [`PresetError::UnknownPreset`] before the filesystem is
///    touched;
/// 2. `<data_dir>/presets/<name>.toml`, when it exists, patched over the
///    built-in rows;
/// 3. `<data_dir>/plugins.toml`, when it exists, patched over the result.
///
/// A row that repeats an id in a later layer is a patch: its config is
/// merge-patched, its `critical` flag is or-ed, its `before`/`after` lists
/// replace only when the later layer sets them, and it keeps its first
/// position. Assembly then mounts the internal tool host and every row, and
/// builds the kernel.
///
/// Loading is read-only. A missing user layer is not an error, and no file or
/// directory is ever created, so repeated calls on the same data directory
/// behave identically.
///
/// # Errors
///
/// - [`PresetError::UnknownPreset`] when `name` is not a built-in preset;
/// - [`PresetError::Io`] when a layer file exists but cannot be read;
/// - [`PresetError::Toml`] with the layer file path when a user layer is not
///   valid TOML or cannot be composed (invalid id, unknown order target,
///   missing critical factory, rejected plugin configuration);
/// - [`PresetError::Bundle`] or [`PresetError::Kernel`] for a failure that
///   cannot be attributed to a user file;
/// - [`PresetError::MissingService`] when the built kernel lost the tool host.
pub fn load(data_dir: Option<&Path>, name: &str) -> Result<Preset, PresetError> {
    let (layers, paths) = layers_with_paths(data_dir, name)?;
    // This loader owns the tool host only: runtime rows are assembled by the
    // runtime factory registry, so passing them to the tool factories would
    // report every runtime row as a missing factory.
    let layers: Vec<Bundle> = layers.into_iter().map(tool_layer).collect();

    tracing::debug!(preset = name, layers = layers.len(), "assembling preset");
    let registry = crate::factory_registry();
    let assembly = assemble_located(&registry, &layers, &paths)?;

    let builder = Kernel::builder().mount(Mounted::bare(HostPlugin));
    let kernel = assembly.mount_into(builder).build()?;
    let host = kernel
        .get::<ToolHost>()
        .ok_or(PresetError::MissingService {
            service: "ToolHost",
        })?;
    Ok(Preset { kernel, host })
}

/// Load the raw layers for a preset without assembling them.
///
/// The returned vector holds the layers from broadest to narrowest, exactly as
/// [`load`] folds them: the built-in preset first, then
/// `<data_dir>/presets/<name>.toml`, then `<data_dir>/plugins.toml`, each only
/// when the file exists. Rows are unmerged and keep their `kind`, so a host
/// that assembles plugins of several kinds can read the same composition the
/// preset sees.
///
/// # Errors
///
/// - [`PresetError::UnknownPreset`] when `name` is not a built-in preset;
/// - [`PresetError::Io`] when a layer file exists but cannot be read;
/// - [`PresetError::Toml`] with the layer file path when a user layer is not
///   valid TOML.
pub fn layers(data_dir: Option<&Path>, name: &str) -> Result<Vec<Bundle>, PresetError> {
    layers_with_paths(data_dir, name).map(|(layers, _)| layers)
}

/// Load layers plus the file each user layer came from.
fn layers_with_paths(
    data_dir: Option<&Path>,
    name: &str,
) -> Result<(Vec<Bundle>, Vec<Option<PathBuf>>), PresetError> {
    let mut layers = vec![builtin_layer(name)?];
    let mut paths: Vec<Option<PathBuf>> = vec![None];

    if let Some(data_dir) = data_dir {
        let preset_path = data_dir.join("presets").join(format!("{name}.toml"));
        if preset_path.is_file() {
            layers.push(read_layer(&preset_path)?);
            paths.push(Some(preset_path));
        }
        let plugins_path = data_dir.join("plugins.toml");
        if plugins_path.is_file() {
            layers.push(read_layer(&plugins_path)?);
            paths.push(Some(plugins_path));
        }
    }
    Ok((layers, paths))
}

/// Keep only tool rows; this loader mounts tool plugins.
fn tool_layer(layer: Bundle) -> Bundle {
    Bundle {
        plugins: layer
            .plugins
            .into_iter()
            .filter(|entry| entry.kind == PluginKind::Tool)
            .collect(),
    }
}

/// Load a preset from [`PresetOptions`].
///
/// # Errors
///
/// The same errors as [`load`].
pub fn load_with(options: &PresetOptions) -> Result<Preset, PresetError> {
    load(options.data_dir.as_deref(), &options.name)
}

const fn builtin_text(name: &str) -> Option<&'static str> {
    match name.as_bytes() {
        b"standard" => Some(STANDARD_PRESET),
        b"minimal" => Some(MINIMAL_PRESET),
        _ => None,
    }
}

/// Parse the compiled-in preset for `name`.
fn builtin_layer(name: &str) -> Result<Bundle, PresetError> {
    let text = builtin_text(name).ok_or_else(|| PresetError::UnknownPreset {
        name: name.to_string(),
    })?;
    toml::from_str(text).map_err(|source| PresetError::Bundle(BundleError::Toml(source)))
}

/// Read and parse one user layer.
fn read_layer(path: &Path) -> Result<Bundle, PresetError> {
    let text = std::fs::read_to_string(path).map_err(|source| PresetError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    toml::from_str(&text).map_err(|source| PresetError::Toml {
        path: path.to_path_buf(),
        message: source.to_string(),
    })
}

/// Assemble every layer, attributing a failure to the narrowest layer that
/// reproduces it.
///
/// The final assembly is the source of truth; only when it fails do the
/// prefixes get re-assembled to find the first layer that cannot stand on its
/// own. That keeps the happy path linear and still reports a user file path for
/// every composition failure.
fn assemble_located(
    registry: &FactoryRegistry,
    layers: &[Bundle],
    paths: &[Option<PathBuf>],
) -> Result<Assembly, PresetError> {
    match assemble(registry, layers) {
        Ok(assembly) => Ok(assembly),
        Err(error) => Err(locate_failure(registry, layers, paths, error)),
    }
}

fn locate_failure(
    registry: &FactoryRegistry,
    layers: &[Bundle],
    paths: &[Option<PathBuf>],
    error: KernelError,
) -> PresetError {
    for prefix in 1..=layers.len() {
        let Err(failure) = assemble(registry, &layers[..prefix]) else {
            continue;
        };
        let index = prefix - 1;
        return match paths.get(index).and_then(Option::as_ref) {
            Some(path) => PresetError::Toml {
                path: path.clone(),
                message: failure.to_string(),
            },
            None => bundle_error(failure),
        };
    }
    bundle_error(error)
}

fn bundle_error(error: KernelError) -> PresetError {
    match error {
        KernelError::Bundle(source) => PresetError::Bundle(source),
        other => PresetError::Kernel(other),
    }
}
