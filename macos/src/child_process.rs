//! 不需要交换标准输入输出的外部程序启动。
use std::{io,process::{Child,Command}};

pub fn spawn(command:&mut Command)->io::Result<Child>{
    command.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    command.spawn()
}
