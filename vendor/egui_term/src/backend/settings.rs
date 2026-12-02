use std::{collections::HashMap, path::PathBuf};

#[derive(Debug, Clone, Default)]
pub struct BackendSettings {
    /// 省略时由系统账户配置选择登录 shell。
    pub shell: Option<String>,
    pub args: Vec<String>,
    /// 仅传给本次 PTY，不修改宿主进程或其他窗格的环境。
    pub env: HashMap<String, String>,
    pub working_directory: Option<PathBuf>,
}
