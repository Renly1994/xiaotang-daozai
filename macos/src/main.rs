//! 岛仔 macOS 桌面应用入口。

use std::process::ExitCode;

#[cfg(target_os = "macos")]
mod diagnostics;
#[cfg(target_os = "macos")]
mod macos_shell;

#[cfg(target_os = "macos")]
fn main() -> ExitCode {
    #[cfg(any(feature = "sdk-js", feature = "sdk-wasm"))]
    if let Some(code) = daozai::sdk_spike::command() {
        return code;
    }

    daozai::locale::set(daozai::model::Settings::load().language);
    diagnostics::install();
    match macos_shell::run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            diagnostics::report(
                daozai::tr!("岛仔启动或运行失败。", "Daozai could not start or encountered an error."),
                &error.to_string(),
            );
            ExitCode::FAILURE
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn main() -> ExitCode {
    eprintln!("岛仔桌面应用仅支持 macOS");
    ExitCode::FAILURE
}
