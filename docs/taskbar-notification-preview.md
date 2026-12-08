# 任务栏通知与调试

任务栏收起态复用 App 的通知队列、常驻配置及播放状态。

- 音量、输入语言、大小写、网络、电源等短通知突出状态与图标。
- 蓝牙、喝水、久坐、会议和专注等低密度通知以一行优先排版。
- 消息、邮件保留标题和正文；验证码使用大字号并保留复制按钮。
- 歌词独立滚动，保留播放标记和已启用的宠物。普通浮岛的音乐布局不作任务栏专用替换。
- 不同通知与常驻项之间的宽度、位置和内容变化带连续过渡。动画期间命中区与当前可见帧一致；过期通知动作按语义身份拒绝。
- 插件待确认标记在关闭详情后保留；恢复默认时回到完整常驻布局。
- 窄或竖向任务栏对文本折行、裁剪并保留关键按钮，空间不足时显示完整项前缀和省略入口。

设置中提供通知调试窗口，可模拟通知、验证码、歌词及插件确认状态。模拟路径不会操作真实设备或发送系统通知；复制和按钮仍须由用户点击。

## 定向检查

所有检查使用独立测试数据目录，不读取用户的米家账号。

```powershell
cargo check --locked --target x86_64-pc-windows-msvc
cargo check --locked --features "sdk-js sdk-material" --target x86_64-pc-windows-msvc
cargo test --locked --features "sdk-js sdk-material" --target x86_64-pc-windows-msvc --lib taskbar_ -- --test-threads=1
cargo test --locked --features "sdk-js sdk-material" --target x86_64-pc-windows-msvc --lib pinned -- --test-threads=1
cargo test --locked --features "sdk-js sdk-material" --target x86_64-pc-windows-msvc --bin daozai taskbar_preview:: -- --test-threads=1
```

原生 live/auto-hide 检查默认忽略，须明确选择才运行。测试不会自行改变任务栏自动隐藏或布局设置。
四边布局导图是离屏渲染；支持 DPI 和缩放组合、通知切换、歌词、常驻项、页面开合与过期动作检查。

本次移植的实际检查记录随 PR 准备材料提供。普通插件继续使用官方 SDK；米家桥、DDC/CI 采集和用户私有配置不包含在此提交中。
