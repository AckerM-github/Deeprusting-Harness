//! 会话服务：把会话的创建、打开与折叠收进一个可替换的服务。
//!
//! 装配层只依赖 [SessionStore] 这个抽象：谁来读写会话日志不再由调用方决定，
//! 而是由 runtime-session 插件行提供。默认实现 [FsSessionStore] 落到
//! std::fs 上的 jsonl 日志，与 drust-session 的落盘格式完全一致。

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use drust_core::{now_ms, SessionId};
use drust_session::paths::session_file;
use drust_session::{
    fold, read_session, Event, EventIds, EventKind, LoadedSession, ModelSelectedData, Origin,
    SessionHeader, SessionView, SessionWriter,
};

use crate::config::{RuntimeConfig, RuntimeError};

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
