//! 会话服务：把会话的创建、打开与折叠收进一个可替换的服务。
//!
//! 装配层只依赖 [SessionStore] 这个抽象：谁来读写会话日志不再由调用方决定，
//! 而是由 runtime-session 插件行提供。默认实现 [FsSessionStore] 落到
//! std::fs 上的 jsonl 日志，与 drust-session 的落盘格式完全一致；
//! [MemorySessionStore] 把同样的字节留在进程内，供测试与临时归档使用。

use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use drust_core::{now_ms, SessionId};
use drust_session::paths::session_file;
use drust_session::{
    create_in_memory, fold, open_in_memory, read_memory, read_session, Event, EventIds, EventKind,
    LoadedSession, ModelSelectedData, Origin, SessionHeader, SessionView, SessionWriter,
};
use serde::Deserialize;

use crate::config::{RuntimeConfig, RuntimeError};

/// 会话存储后端；`runtime-session` 行用它选择默认 store 实现。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionBackend {
    /// 落盘到 `data_dir/sessions`（或 `sessions_dir`）的 jsonl 文件。
    #[default]
    Fs,
    /// 进程内存储；只在当前 runtime 实例内有效，跨轮共享需由宿主注入同一 store。
    Memory,
}

/// 当前会话的句柄：会话 id 与一次性取走的 writer 槽。
///
/// 由 `runtime-session` 插件在 apply 里构造；`Runtime::take_session_writer`
/// 通过它取走唯一 writer。关键不变量：writer 只能被取走一次，clone 句柄不会
/// 复制 writer。
#[derive(Clone)]
pub struct SessionHandle {
    session_id: String,
    writer: Arc<Mutex<Option<SessionWriter>>>,
}

impl SessionHandle {
    pub(crate) fn new(writer: SessionWriter) -> Self {
        let session_id = writer.session_id().to_string();
        Self {
            session_id,
            writer: Arc::new(Mutex::new(Some(writer))),
        }
    }

    /// 当前会话 id。
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// 取走 writer；重复调用返回 None。
    pub fn take_writer(&self) -> Option<SessionWriter> {
        self.writer
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
    }
}

impl fmt::Debug for SessionHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionHandle")
            .field("session_id", &self.session_id)
            .field(
                "writer_taken",
                &self
                    .writer
                    .lock()
                    .map(|slot| slot.is_none())
                    .unwrap_or(false),
            )
            .finish()
    }
}

/// 会话存储的抽象。
///
/// 三个方法覆盖了运行时需要的全部会话能力：开始一轮、读回一轮、把日志折叠成
/// 视图。实现可以换成内存版（测试）、远程版或其它落盘布局。
pub trait SessionStore: Send + Sync {
    /// 打开已有会话，或新建一个会话。
    fn open(&self, data_dir: &Path, session: Option<&str>) -> Result<SessionWriter, RuntimeError>;

    /// 读回一个会话的 header 与事件流。
    fn read(&self, data_dir: &Path, session: &SessionId) -> Result<LoadedSession, RuntimeError>;

    /// 把日志折叠成视图。
    fn fold(&self, header: &SessionHeader, events: &[Event]) -> SessionView;
}

/// 类型化服务：会话存储。
#[derive(Clone)]
pub struct SessionService(Arc<dyn SessionStore>);

impl SessionService {
    /// 用一个存储实现创建服务。
    pub fn new(store: Arc<dyn SessionStore>) -> Self {
        Self(store)
    }

    /// 共享同一份底层 store；`HostServices` 用它跨轮复用会话存储。
    pub fn store(&self) -> Arc<dyn SessionStore> {
        self.0.clone()
    }

    /// 打开已有会话，或新建一个会话。
    pub fn open(
        &self,
        data_dir: &Path,
        session: Option<&str>,
    ) -> Result<SessionWriter, RuntimeError> {
        self.0.open(data_dir, session)
    }

    /// 读回一个会话的 header 与事件流。
    pub fn read(
        &self,
        data_dir: &Path,
        session: &SessionId,
    ) -> Result<LoadedSession, RuntimeError> {
        self.0.read(data_dir, session)
    }

    /// 把日志折叠成视图。
    pub fn fold(&self, header: &SessionHeader, events: &[Event]) -> SessionView {
        self.0.fold(header, events)
    }
}

impl fmt::Debug for SessionService {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionService").finish_non_exhaustive()
    }
}

/// 落盘实现：每次打开会话都读写 sessions 目录下的 jsonl 文件。
pub struct FsSessionStore {
    /// 显式会话目录；None 表示 data_dir/sessions。
    pub sessions_dir: Option<PathBuf>,
    /// 新建会话写进 header 的工作目录。
    pub cwd: PathBuf,
    /// 新建会话写进 header 的 preset 名。
    pub preset: String,
    /// 新建会话写进 header 的来源。
    pub origin: Origin,
    /// model.selected 事件里的 provider 名。
    pub provider: String,
    /// model.selected 事件里的模型名。
    pub model: String,
}

impl FsSessionStore {
    /// 从运行时配置派生一个存储：会话目录与 header 字段都来自配置。
    pub fn from_config(config: &RuntimeConfig, provider: &str, model: &str) -> Self {
        Self {
            sessions_dir: config.sessions_dir.clone(),
            cwd: config.cwd.clone(),
            preset: config
                .preset
                .clone()
                .unwrap_or_else(|| "standard".to_string()),
            origin: config.session_origin,
            provider: provider.to_string(),
            model: model.to_string(),
        }
    }

    /// 解析会话目录：显式目录优先，否则落在 data_dir/sessions。
    fn resolve_dir(&self, data_dir: &Path) -> PathBuf {
        self.sessions_dir
            .clone()
            .unwrap_or_else(|| data_dir.join("sessions"))
    }
}

impl SessionStore for FsSessionStore {
    fn open(&self, data_dir: &Path, session: Option<&str>) -> Result<SessionWriter, RuntimeError> {
        let dir = self.resolve_dir(data_dir);
        std::fs::create_dir_all(&dir)?;
        match session {
            None => {
                let header = SessionHeader::new(
                    SessionId::new(),
                    now_ms(),
                    self.cwd.display().to_string(),
                    self.preset.clone(),
                    self.origin,
                );
                let mut writer = SessionWriter::create(&dir, header)?;
                writer.append(
                    EventIds::default(),
                    EventKind::ModelSelected(ModelSelectedData {
                        provider: self.provider.clone(),
                        model: self.model.clone(),
                    }),
                )?;
                Ok(writer)
            }
            Some(id) => {
                let parsed = SessionId::parse(id)
                    .map_err(|error| RuntimeError::InvalidSessionId(format!("{id}: {error}")))?;
                if !session_file(&dir, &parsed).is_file() {
                    return Err(RuntimeError::UnknownSession(id.to_string()));
                }
                SessionWriter::open(&dir, parsed).map_err(RuntimeError::Session)
            }
        }
    }

    fn read(&self, data_dir: &Path, session: &SessionId) -> Result<LoadedSession, RuntimeError> {
        let dir = self.resolve_dir(data_dir);
        if !session_file(&dir, session).is_file() {
            return Err(RuntimeError::UnknownSession(session.to_string()));
        }
        read_session(&dir, session.clone()).map_err(RuntimeError::Session)
    }

    fn fold(&self, header: &SessionHeader, events: &[Event]) -> SessionView {
        fold(header, events)
    }
}

/// 内存实现：会话字节留在进程内，进程结束即消失。
///
/// 会话表持有每个会话的一份 Arc 克隆，写者关闭后字节仍由表保留；再次打开时
/// 写者与表共享同一份缓冲，因此追加对 [MemorySessionStore::load] 立即可见。
/// 与 [FsSessionStore] 的可见行为一致：新建会话同样先写 `model.selected`。
pub struct MemorySessionStore {
    /// 会话表：id → header 与日志字节。
    sessions: Arc<Mutex<HashMap<String, StoredSession>>>,
    /// 新建会话写进 header 的工作目录。
    pub cwd: PathBuf,
    /// 新建会话写进 header 的 preset 名。
    pub preset: String,
    /// 新建会话写进 header 的来源。
    pub origin: Origin,
    /// model.selected 事件里的 provider 名。
    pub provider: String,
    /// model.selected 事件里的模型名。
    pub model: String,
}

/// 内存表里的一份会话。
struct StoredSession {
    /// 不可变的 header，与字节第 1 行一致。
    header: SessionHeader,
    /// 完整的 jsonl 字节，与写者共享。
    bytes: Arc<Mutex<Vec<u8>>>,
}

impl MemorySessionStore {
    /// 从运行时配置派生一个内存存储：header 字段与 [FsSessionStore] 同源。
    pub fn from_config(config: &RuntimeConfig, provider: &str, model: &str) -> Self {
        Self {
            sessions: Arc::new(Mutex::new(HashMap::new())),
            cwd: config.cwd.clone(),
            preset: config
                .preset
                .clone()
                .unwrap_or_else(|| "standard".to_string()),
            origin: config.session_origin,
            provider: provider.to_string(),
            model: model.to_string(),
        }
    }

    /// 读回一个内存会话；未知 id 返回 [RuntimeError::UnknownSession]。
    ///
    /// # Errors
    ///
    /// id 格式非法、会话不存在，或内存日志损坏时返回错误。
    pub fn load(&self, id: &str) -> Result<LoadedSession, RuntimeError> {
        let parsed = SessionId::parse(id)
            .map_err(|error| RuntimeError::InvalidSessionId(format!("{id}: {error}")))?;
        self.load_session(&parsed)
    }

    /// 当前内存里的全部会话 id，按字典序。
    pub fn ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = self.sessions().keys().cloned().collect();
        ids.sort();
        ids
    }

    /// 会话表加锁；poison 只说明某个线程 panic 过，表本身仍可信。
    fn sessions(&self) -> MutexGuard<'_, HashMap<String, StoredSession>> {
        self.sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 读回一份会话：先取表的快照，再在缓冲自己的锁里解析，避免长时间占表。
    fn load_session(&self, session: &SessionId) -> Result<LoadedSession, RuntimeError> {
        let (header, bytes) = {
            let table = self.sessions();
            let stored = table
                .get(session.as_str())
                .ok_or_else(|| RuntimeError::UnknownSession(session.to_string()))?;
            (stored.header.clone(), Arc::clone(&stored.bytes))
        };
        // 写者可能正在追加，这里读到的是某一瞬间的完整字节快照。
        let data = bytes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        read_memory(&header, &data).map_err(RuntimeError::Session)
    }
}

impl SessionStore for MemorySessionStore {
    fn open(&self, _data_dir: &Path, session: Option<&str>) -> Result<SessionWriter, RuntimeError> {
        match session {
            None => {
                let header = SessionHeader::new(
                    SessionId::new(),
                    now_ms(),
                    self.cwd.display().to_string(),
                    self.preset.clone(),
                    self.origin,
                );
                let id = header.id.clone();
                let (mut writer, bytes) = create_in_memory(header.clone())?;
                writer.append(
                    EventIds::default(),
                    EventKind::ModelSelected(ModelSelectedData {
                        provider: self.provider.clone(),
                        model: self.model.clone(),
                    }),
                )?;
                self.sessions()
                    .insert(id.to_string(), StoredSession { header, bytes });
                Ok(writer)
            }
            Some(id) => {
                let parsed = SessionId::parse(id)
                    .map_err(|error| RuntimeError::InvalidSessionId(format!("{id}: {error}")))?;
                let (header, bytes) = {
                    let table = self.sessions();
                    let stored = table
                        .get(parsed.as_str())
                        .ok_or_else(|| RuntimeError::UnknownSession(id.to_string()))?;
                    (stored.header.clone(), Arc::clone(&stored.bytes))
                };
                open_in_memory(header, bytes).map_err(RuntimeError::Session)
            }
        }
    }

    fn read(&self, _data_dir: &Path, session: &SessionId) -> Result<LoadedSession, RuntimeError> {
        self.load_session(session)
    }

    fn fold(&self, header: &SessionHeader, events: &[Event]) -> SessionView {
        fold(header, events)
    }
}
