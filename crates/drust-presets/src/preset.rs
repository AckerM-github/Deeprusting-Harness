//! 预设的加载：把内置 TOML + 用户层折叠成一份声明式行清单。
//!
//! 负责：按“由宽到窄”的顺序叠层、把层解析成 bundle、合并同 id 行、提供行级
//! 查询与失败定位。不负责：装配 kernel 或构造任何插件——工具行与运行时行都由
//! `drust-runtime` 挂到同一个主 kernel 上（工具行经 [crate::build_tool_plugin]）。
//! 关键不变量：加载只读，缺用户层不算错误，也绝不创建任何文件/目录。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use drust_kernel::{Bundle, BundleEntry, Ctx, KernelError, PluginKind, Services};
use drust_tools::Registry;

use crate::error::PresetError;
use crate::host::ToolHost;
use crate::tools::build_tool_plugin;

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

/// 加载后的预设：原始分层与合并后的声明式行。
///
/// 这里只有配置数据，没有 kernel、没有工具实例；宿主（runtime）按行构建插件并
/// 挂到自己的主 kernel 上，工具行 schema 因此也来自主 kernel 的 `plugin_schemas()`。
#[derive(Debug)]
pub struct Preset {
    name: String,
    layers: Vec<Bundle>,
    rows: Vec<BundleEntry>,
}

impl Preset {
    /// 预设名（`standard` / `minimal`）。
    pub fn name(&self) -> &str {
        &self.name
    }

    /// 由宽到窄的原始分层，未合并；与 [layers] 的返回顺序一致。
    pub fn layers(&self) -> &[Bundle] {
        &self.layers
    }

    /// 合并后的全部行（同 id 已做配置补丁），顺序沿用首次出现的位置。
    pub fn rows(&self) -> &[BundleEntry] {
        &self.rows
    }

    /// 合并后各行的 id，按声明顺序。
    pub fn ids(&self) -> Vec<&str> {
        self.rows.iter().map(|row| row.id.as_str()).collect()
    }

    /// 合并后、未被停用的工具行（`kind == tool` 且 `inactive != Some(true)`），按声明顺序。
    pub fn tool_rows(&self) -> Vec<&BundleEntry> {
        self.rows
            .iter()
            .filter(|row| row.kind == PluginKind::Tool && row.inactive != Some(true))
            .collect()
    }
}

/// 加载预设并合并成一个声明式行清单。
///
/// 叠层顺序由宽到窄，与 kernel bundle 模型一致：
///
/// 1. 名为 `name` 的内置预设（[builtin_names]）；名字未知时在碰文件系统之前就失败；
/// 2. `<data_dir>/presets/<name>.toml`（若存在），补丁到内置行之上；
/// 3. `<data_dir>/plugins.toml`（若存在），再补丁到结果之上。
///
/// 后一层重复某个 id 即视为补丁：config 做合并补丁，`critical` 取或，
/// `before`/`after` 仅在后一层显式给出时替换，`inactive` 显式给出时覆盖
/// （`true` 停用、`false` 重新启用），行位置沿用首次出现的位置。
///
/// 加载是只读的：缺用户层不算错误，也不创建任何文件或目录，因此对同一数据目录
/// 反复调用结果一致。
///
/// # Errors
///
/// - [`PresetError::UnknownPreset`]：`name` 不是内置预设；
/// - [`PresetError::Io`]：层文件存在但读不了；
/// - [`PresetError::Toml`]（带层文件路径）：用户层 TOML 非法；
/// - [`PresetError::Bundle`]：合并失败（同层重复 id、同 id 改插件名等）。
pub fn load(data_dir: Option<&Path>, name: &str) -> Result<Preset, PresetError> {
    let (layers, _paths) = layers_with_paths(data_dir, name)?;
    let merged = Bundle::merged(&layers).map_err(PresetError::Kernel)?;
    Ok(Preset {
        name: name.to_string(),
        layers,
        rows: merged.plugins,
    })
}

/// 只加载预设的原始层，不做合并。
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
    Ok((normalize_legacy_layers(&layers), paths))
}

/// 把旧的分立策略行（asker/compaction/prune/auto-title）迁移到合并后的
/// `runtime-policy` 行：旧行 `inactive = true` 映射为对应配置开关 `false`，
/// 否则为 `true`；同一层内与已存在的 `runtime-policy` 合并，保持首个位置。
///
/// 这是纯声明层迁移：不改文件、不调用工厂；增量层（用户 preset/plugins.toml）
/// 仍按后层补丁语义与标准基线合并。调用方可以重复调用（幂等）。
pub fn normalize_legacy_layers(layers: &[Bundle]) -> Vec<Bundle> {
    layers.iter().map(normalize_legacy_layer).collect()
}

fn normalize_legacy_layer(layer: &Bundle) -> Bundle {
    let mut plugins: Vec<BundleEntry> = Vec::with_capacity(layer.plugins.len());
    let mut policy_pos: Option<usize> = None;
    for row in &layer.plugins {
        if let Some(field) = legacy_policy_field(&row.id, &row.plugin) {
            let enabled = row.inactive != Some(true);
            match policy_pos {
                Some(index) => set_policy_flag(&mut plugins[index], field, enabled),
                None => {
                    let mut policy = BundleEntry {
                        id: POLICY_PLUGIN_ID.to_string(),
                        plugin: POLICY_PLUGIN_ID.to_string(),
                        kind: PluginKind::Runtime,
                        config: serde_json::json!({}),
                        before: Vec::new(),
                        after: Vec::new(),
                        critical: row.critical,
                        inactive: None,
                    };
                    set_policy_flag(&mut policy, field, enabled);
                    policy_pos = Some(plugins.len());
                    plugins.push(policy);
                }
            }
            continue;
        }
        if row.id == POLICY_PLUGIN_ID && row.plugin == POLICY_PLUGIN_ID {
            match policy_pos {
                Some(index) => {
                    // 同层重复的 runtime-policy 行合并为一条（旧配置补丁语义）；
                    // 旧策略行带来的开关按出现顺序覆盖。
                    let config = row.config.clone();
                    if !config.is_null() {
                        if let (Some(target), Some(source)) =
                            (plugins[index].config.as_object_mut(), config.as_object())
                        {
                            for (key, value) in source {
                                target.insert(key.clone(), value.clone());
                            }
                        } else {
                            plugins[index].config = config;
                        }
                    }
                    plugins[index].critical |= row.critical;
                    if row.inactive.is_some() {
                        plugins[index].inactive = row.inactive;
                    }
                }
                None => {
                    policy_pos = Some(plugins.len());
                    plugins.push(row.clone());
                }
            }
            continue;
        }
        plugins.push(row.clone());
    }
    Bundle { plugins }
}

fn legacy_policy_field(id: &str, plugin: &str) -> Option<&'static str> {
    if id != plugin {
        return None;
    }
    match plugin {
        "runtime-asker" => Some("asker"),
        "runtime-compaction" => Some("compaction"),
        "runtime-prune" => Some("prune"),
        "runtime-auto-title" => Some("auto_title"),
        _ => None,
    }
}

fn set_policy_flag(row: &mut BundleEntry, field: &str, enabled: bool) {
    if let Some(object) = row.config.as_object_mut() {
        object.insert(field.to_string(), serde_json::Value::Bool(enabled));
    } else {
        row.config = serde_json::json!({ field: enabled });
    }
}

const POLICY_PLUGIN_ID: &str = "runtime-policy";

/// 按 [PresetOptions] 加载预设。
///
/// # Errors
///
/// 与 [load] 相同。
pub fn load_with(options: &PresetOptions) -> Result<Preset, PresetError> {
    load(options.data_dir.as_deref(), &options.name)
}

/// 只按预设的工具行构建一张工具表（评测等不启动 runtime 的宿主）。
///
/// 与主 kernel 使用同一批工具行工厂与 [ToolHost]；不读 provider、不写文件。
/// 非 critical 行缺工厂时跳过，critical 行缺工厂或配置/应用失败返回错误。
///
/// # Errors
///
/// - [`PresetError::UnknownPreset`] / [`PresetError::Io`] / [`PresetError::Toml`]：同 [load]；
/// - [`PresetError::Kernel`]：工具行配置非法、应用失败或 critical 行缺工厂。
pub fn tool_registry(data_dir: Option<&Path>, name: &str) -> Result<Registry, PresetError> {
    let preset = load(data_dir, name)?;
    let services = Arc::new(Services::new());
    let host = ToolHost::new(Registry::new());
    services
        .provide(host.clone())
        .map_err(PresetError::Kernel)?;
    for row in preset.tool_rows() {
        let plugin = match build_tool_plugin(&row.plugin, &row.config)? {
            Some(plugin) => plugin,
            None if row.critical => {
                return Err(PresetError::Kernel(KernelError::Bundle(
                    drust_kernel::BundleError::MissingFactory {
                        id: row.id.clone(),
                        plugin: row.plugin.clone(),
                    },
                )))
            }
            None => {
                tracing::warn!(
                    id = %row.id,
                    plugin = %row.plugin,
                    "tool factory is unknown; skipping non-critical row"
                );
                continue;
            }
        };
        let ctx = Ctx::new(Arc::clone(&services), plugin.id());
        plugin.apply(&ctx, &row.config)?;
    }
    let registry = host.registry().clone();
    Ok(registry)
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
    toml::from_str(text)
        .map_err(|source| PresetError::Bundle(drust_kernel::BundleError::Toml(source)))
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

/// 把 kernel 错误定位到最窄用户层文件里的具体行号。
///
/// runtime 之类自己建 kernel 的宿主拿不到层路径，可以在装配失败后调用本函数，
/// 把 [KernelError] 里的肇事插件 id 映射回 `<data_dir>/presets/<name>.toml`
/// 或 `<data_dir>/plugins.toml` 的具体行。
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

// 从错误里取出“哪个插件行该负责”；组合级错误（如环）没有单一肇事者。
fn failure_plugin_id(failure: &KernelError) -> Option<&str> {
    match failure {
        KernelError::Config { plugin, .. } => Some(plugin.as_str()),
        KernelError::Apply { id, .. } => Some(id.as_str()),
        KernelError::UnknownRequirement { plugin, .. } => Some(plugin.as_str()),
        KernelError::UnknownPlugin { id } => Some(id.as_str()),
        KernelError::EntryFailed { id, .. } => Some(id.as_str()),
        KernelError::UnknownOrderTarget { plugin, .. } => Some(plugin.as_str()),
        KernelError::ProvidesMismatch { plugin, .. }
        | KernelError::UndeclaredProvide { plugin, .. }
        | KernelError::ServiceAlreadyProvided { plugin, .. }
        | KernelError::ServiceTableSealed { plugin, .. } => Some(plugin.as_str()),
        KernelError::Bundle(bundle) => match bundle {
            drust_kernel::BundleError::DuplicateId { id }
            | drust_kernel::BundleError::InvalidId { id }
            | drust_kernel::BundleError::MissingFactory { id, .. }
            | drust_kernel::BundleError::Factory { id, .. }
            | drust_kernel::BundleError::UnknownOrderTarget { id, .. }
            | drust_kernel::BundleError::PluginChanged { id, .. } => Some(id.as_str()),
            drust_kernel::BundleError::IdMismatch { declared, .. } => Some(declared.as_str()),
            drust_kernel::BundleError::Toml(_) => None,
        },
        KernelError::Cycle(_)
        | KernelError::Duplicate(_)
        | KernelError::DuplicateService { .. }
        | KernelError::MissingService { .. }
        | KernelError::NothingApplied { .. } => None,
    }
}
