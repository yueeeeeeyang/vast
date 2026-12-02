use std::path::PathBuf;

#[derive(Debug, Clone, Default)]
pub struct BackendSettings {
    /// 省略时由系统账户配置选择登录 shell。
    pub shell: Option<String>,
    pub args: Vec<String>,
    pub working_directory: Option<PathBuf>,
}
