//! 保存用户选定的本机应用映射。脚本只能使用宿主签发的 ID。

use super::*;
#[derive(Clone, Deserialize, Serialize)]
pub(super) struct Grant {
    pub(super) target: PathBuf,
    pub(super) name: String,
}
