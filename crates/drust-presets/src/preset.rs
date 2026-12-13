//! 预设的加载与装配：把内置 TOML + 用户层折叠成一个可运行的 kernel。
//!
//! 负责：按“由宽到窄”的顺序叠层、把层解析成 bundle、装配 kernel、取出工具表。
//! 不负责：运行时行（provider/policy/telemetry…）的装配——那由 runtime 工厂注册表做，
//! 因此本文件在装配前只保留 `kind == tool` 的行。
//! 关键不变量：加载只读，缺用户层不算错误，也绝不创建任何文件/目录。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use drust_kernel::{
    assemble, Assembly, Bundle, BundleError, Kernel, KernelError, Mounted, PluginKind,
    Registry as FactoryRegistry,
};
use drust_tools::{Registry, ToolSpecView};

use crate::error::PresetError;
use crate::host::{HostPlugin, ToolHost, HOST_PLUGIN_ID};

/// 标准预设，编译期从仓库 `presets/standard.toml` 嵌入二进制。
const STANDARD_PRESET: &str = include_str!("../../../presets/standard.toml");

/// 最小预设，编译期从仓库 `presets/minimal.toml` 嵌入二进制。
const MINIMAL_PRESET: &str = include_str!("../../../presets/minimal.toml");

// 内置预设名的白名单；顺序即产品展示顺序。
const BUILTIN_NAMES: &[&str] = &["standard", "minimal"];

/// 编译进二进制的内置预设名，按产品展示顺序排列。
pub fn builtin_names() -> &'static [&'static str] {
    BUILTIN_NAMES
}

/// [`load`] 所需的全部输入，打包成结构体便于宿主传递。
#[derive(Debug, Clone, Default)]
pub struct PresetOptions {
    /// 可能包含 `presets/<name>.toml` 与 `plugins.toml` 的数据目录。
    pub data_dir: Option<PathBuf>,
    /// 内置预设名（`standard` / `minimal`）。
    pub name: String,
}

impl PresetOptions {
    /// 指定内置预设名、不带用户层的选项。
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            data_dir: None,
            name: name.into(),
        }
    }

    /// 设置用户层（`presets/<name>.toml`、`plugins.toml`）的读取目录。
    pub fn with_data_dir(mut self, data_dir: impl Into<PathBuf>) -> Self {
        self.data_dir = Some(data_dir.into());
        self
    }
}

/// 由预设装配出来的 kernel，以及其插件填充好的工具表。
#[derive(Debug)]
pub struct Preset {
    kernel: Kernel,
    host: Arc<ToolHost>,
}

impl Preset {
    /// 预设插件 id，按实际 apply 顺序排列。
    ///
    /// 内部 host 插件不是预设行，故被过滤掉；返回值正好是 bundle 组合出的 id 集合。
    pub fn ids(&self) -> Vec<&'static str> {
        self.kernel
            .applied()
            .iter()
            .copied()
            .filter(|id| *id != HOST_PLUGIN_ID)
            .collect()
    }

    /// 装配完成的工具表。
    ///
    /// 返回的是快照：之后对 [`ToolHost`] 的修改不会反映进来，改这份表也不影响预设。
    pub fn tools(&self) -> Registry {
        self.host.registry().clone()
    }

    /// 所有已注册工具规格，按工具名排序。
    pub fn tool_specs(&self) -> Vec<ToolSpecView> {
        self.host.registry().specs()
    }

    /// 已装配、可运行的 kernel。
    pub fn kernel(&self) -> &Kernel {
        &self.kernel
    }
}

/// 加载预设并装配成 kernel。
///
/// 叠层顺序由宽到窄，与 kernel bundle 模型一致：
///
/// 1. 名为 `name` 的内置预设（[builtin_names]）；名字未知时在碰文件系统之前就失败；
/// 2. `<data_dir>/presets/<name>.toml`（若存在），补丁到内置行之上；
/// 3. `<data_dir>/plugins.toml`（若存在），再补丁到结果之上。
///
/// 后一层重复某个 id 即视为补丁：config 做合并补丁，`critical` 取或，
/// `before`/`after` 仅在后一层显式给出时替换，行位置沿用首次出现的位置。
/// 装配阶段挂载内部工具 host 与所有行，最后构建 kernel。
///
/// 加载是只读的：缺用户层不算错误，也不创建任何文件或目录，因此对同一数据目录
/// 反复调用结果一致。
///
/// # Errors
///
/// - [`PresetError::UnknownPreset`]：`name` 不是内置预设；
/// - [`PresetError::Io`]：层文件存在但读不了；
/// - [`PresetError::Toml`]（带层文件路径）：用户层 TOML 非法，或无法组合
///   （非法 id、未知排序目标、critical 工厂缺失、插件配置被拒）；
/// - [`PresetError::Bundle`] / [`PresetError::Kernel`]：无法归因到用户文件的失败；
/// - [`PresetError::MissingService`]：构建出的 kernel 丢了工具 host。
pub fn load(data_dir: Option<&Path>, name: &str) -> Result<Preset, PresetError> {
    let (layers, paths) = layers_with_paths(data_dir, name)?;
    // 本加载器只管工具 host：运行时行由 runtime 工厂注册表装配，
    // 若把它们交给工具工厂，会被逐个报成“缺工厂”。
    let layers: Vec<Bundle> = layers.into_iter().map(tool_layer).collect();

    tracing::debug!(preset = name, layers = layers.len(), "assembling preset");
    let registry = crate::factory_registry();
    let assembly = assemble_located(&registry, &layers, &paths)?;

    // 真实装配路径显式打开配置校验：坏配置在 apply 之前就以带 JSON Pointer 的
    // KernelError::Config 暴露，再由 locate_failure 定位到 TOML 行。
    let builder = Kernel::builder()
        .validate_config(true)
        .mount(Mounted::bare(HostPlugin));
    let kernel = assembly.mount_into(builder).build()?;
    let host = kernel
        .get::<ToolHost>()
        .ok_or(PresetError::MissingService {
            service: "ToolHost",
        })?;
    Ok(Preset { kernel, host })
}

/// 只加载预设的原始层，不做装配。
///
/// 返回的向量由宽到窄排列，与 [load] 折叠的顺序一致：先内置预设，再
/// `<data_dir>/presets/<name>.toml`，最后 `<data_dir>/plugins.toml`，
/// 每个文件都只在存在时出现。行未合并且保留 `kind`，方便同时装配多种
/// 插件类型的宿主读到与预设相同的组合。
///
/// # Errors
///
/// - [`PresetError::UnknownPreset`]：`name` 不是内置预设；
/// - [`PresetError::Io`]：层文件存在但读不了；
/// - [`PresetError::Toml`]（带层文件路径）：用户层 TOML 非法。
pub fn layers(data_dir: Option<&Path>, name: &str) -> Result<Vec<Bundle>, PresetError> {
    layers_with_paths(data_dir, name).map(|(layers, _)| layers)
}

/// 加载各层，并记录每个用户层来自哪个文件（内置层对应 `None`）。
///
/// 路径向量与层向量一一对应，供后续归因失败用。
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

/// 只保留 `kind == tool` 的行：本加载器只装配工具插件（运行时行另有主人）。
fn tool_layer(layer: Bundle) -> Bundle {
    Bundle {
        plugins: layer
            .plugins
            .into_iter()
            .filter(|entry| entry.kind == PluginKind::Tool)
            .collect(),
    }
}

/// 按 [PresetOptions] 加载预设。
///
/// # Errors
///
/// 与 [load] 相同。
pub fn load_with(options: &PresetOptions) -> Result<Preset, PresetError> {
    load(options.data_dir.as_deref(), &options.name)
}

// 用字节串匹配而不是字符串：避免为两个固定名字分配，也保证 match 是常量模式。
const fn builtin_text(name: &str) -> Option<&'static str> {
    match name.as_bytes() {
        b"standard" => Some(STANDARD_PRESET),
        b"minimal" => Some(MINIMAL_PRESET),
        _ => None,
    }
}

/// 解析 `name` 对应的内嵌预设 TOML。
fn builtin_layer(name: &str) -> Result<Bundle, PresetError> {
    let text = builtin_text(name).ok_or_else(|| PresetError::UnknownPreset {
        name: name.to_string(),
    })?;
    toml::from_str(text).map_err(|source| PresetError::Bundle(BundleError::Toml(source)))
}

/// 读取并解析一个用户层文件。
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

/// 装配全部层，并把失败归因到能复现它的最窄那一层。
///
/// 以最终装配为准；只有它失败时，才逐个重装前缀层，找到第一个“自己就站不住”
/// 的层。这样成功路径保持线性，同时每个组合失败都能报出用户文件路径。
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

// 从最宽的前缀开始重装，第一个失败的前缀即问题层：
// 内置层（paths 为 None）失败则退化为 Bundle/Kernel 错误。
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
                message: with_source_line(path, &failure),
            },
            None => bundle_error(failure),
        };
    }
    bundle_error(error)
}

/// 把失败定位到层文件里声明该插件 id 的行。
///
/// 只有错误本身带“肇事插件 id”时才定位（配置校验、工厂失败、未知排序目标、
/// apply 失败…）；定位不到时保留原始错误文本，绝不编造行号。
fn with_source_line(path: &Path, failure: &KernelError) -> String {
    let message = failure.to_string();
    let Some(id) = failure_plugin_id(failure) else {
        return message;
    };
    match locate_plugin_line(path, id) {
        Some(line) => format!("{message} (line {line})"),
        None => message,
    }
}

// 从错误里取出“哪个插件行该负责”；组合级错误（如环）没有单一肇事者。
fn failure_plugin_id(failure: &KernelError) -> Option<&str> {
    match failure {
        KernelError::Config { plugin, .. } => Some(plugin.as_str()),
        KernelError::Apply { id, .. } => Some(id.as_str()),
        KernelError::UnknownRequirement { plugin, .. } => Some(plugin.as_str()),
        KernelError::UnknownPlugin { id } => Some(id.as_str()),
        KernelError::UnknownOrderTarget { plugin, .. } => Some(plugin.as_str()),
        KernelError::Bundle(bundle) => match bundle {
            BundleError::DuplicateId { id }
            | BundleError::InvalidId { id }
            | BundleError::MissingFactory { id, .. }
            | BundleError::Factory { id, .. }
            | BundleError::UnknownOrderTarget { id, .. }
            | BundleError::PluginChanged { id, .. } => Some(id.as_str()),
            BundleError::IdMismatch { declared, .. } => Some(declared.as_str()),
            BundleError::Toml(_) => None,
        },
        KernelError::Cycle(_)
        | KernelError::Duplicate(_)
        | KernelError::MissingService { .. }
        | KernelError::NothingApplied { .. } => None,
    }
}

/// 把自己装配 kernel 的宿主（如 runtime）的错误定位到用户层文件与行号。
///
/// [load] 内部走同一套归因；runtime 之类自己建 kernel 的宿主拿不到层路径，
/// 可以在装配失败后调用本函数，把 [KernelError] 里的肇事插件 id 映射回
/// `<data_dir>/presets/<name>.toml` 或 `<data_dir>/plugins.toml` 的具体行。
///
/// 由窄到宽查找：同一 id 可能同时出现在预设层与 plugins.toml，最窄一层才是
/// 用户实际要改的那行。内置层（仓库自带 TOML）出错属于仓库 bug，返回 None。
pub fn locate_failure_in_layers(
    data_dir: Option<&Path>,
    name: &str,
    failure: &KernelError,
) -> Option<(PathBuf, usize)> {
    let id = failure_plugin_id(failure)?;
    let (_, paths) = layers_with_paths(data_dir, name).ok()?;
    paths
        .iter()
        .rev()
        .flatten()
        .find_map(|path| locate_plugin_line(path, id).map(|line| (path.clone(), line)))
}

/// 在 TOML 文件里找出 `id = "<id>"` 所在的 1 基行号。
///
/// 逐行扫描而不是用 toml 的 span：kernel 的配置错误只带插件 id，不带源位置；
/// 行扫描对两种引号、缩进与行尾注释都成立，且文件读不了时安静地返回 `None`。
pub fn locate_plugin_line(path: &Path, id: &str) -> Option<usize> {
    let text = std::fs::read_to_string(path).ok()?;
    text.lines()
        .position(|line| line_declares_id(line, id))
        .map(|index| index + 1)
}

// 判断一行是否是 `id = "<id>"` 形式的行（忽略缩进、引号风格与行尾注释）。
fn line_declares_id(line: &str, id: &str) -> bool {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return false;
    }
    let Some((key, value)) = line.split_once('=') else {
        return false;
    };
    if key.trim() != "id" {
        return false;
    }
    // 去掉可能存在的行尾注释：引号内的内容不含注释起始符，因此从两侧引号截取即可。
    let value = value.trim();
    let value = value
        .strip_prefix('"')
        .and_then(|rest| rest.split('"').next())
        .or_else(|| {
            value
                .strip_prefix('\'')
                .and_then(|rest| rest.split('\'').next())
        });
    value == Some(id)
}

// KernelError 里的 Bundle 子错误原样上抛，其余包装成 Kernel 变体。
fn bundle_error(error: KernelError) -> PresetError {
    match error {
        KernelError::Bundle(source) => PresetError::Bundle(source),
        other => PresetError::Kernel(other),
    }
}
