# HECATE EX7 Ultra / WOB 雨75 V2 合成界面示例

本目录保存两款设备的合成界面示例、固定样本及复现夹具，用于审查设备列表、详情、常驻与接收器适配的展示行为。界面生成及运行代码验证基于 `c26376435dbcf3dfb407520cd697b928d34e2374`；本目录的加入不改变运行代码。

## 材料

- [合成样本](synthetic-fixtures.json)：固定型号、电量、充电状态和连接类型；没有真实设备标识。
- [截图生成夹具](native-usb-submission-previews.rs)及 [复现脚本](render-screenshots.ps1)：复用仓库已有无窗口 UI 和软件光栅器，不添加依赖、不修改投稿分支。
- [截图清单](screenshots/manifest.json)：图片尺寸与 SHA-256。

## 界面示例与证据边界

全部 PNG 由对应源码的真实界面绘制代码在隔离数据目录中输出，不是手绘界面或真实桌面抓屏。图片中明确标注“合成数据 · 投稿界面示例 · 非实机读数”。样本固定为 HECATE 70%、雨75无线 37%、雨75有线 38%（充电中）。

| 图片 | 展示内容 |
| --- | --- |
| [01-device-list.png](screenshots/01-device-list.png) | 三个连接实例在普通设备列表中分别展示，鼠标与键盘图标 |
| [02-hecate-detail.png](screenshots/02-hecate-detail.png) | HECATE 鼠标详情与 2.4G 来源 |
| [03-rainy75-wireless-detail.png](screenshots/03-rainy75-wireless-detail.png) | 雨75无线键盘详情与 2.4G 来源 |
| [04-rainy75-wired-detail.png](screenshots/04-rainy75-wired-detail.png) | 雨75有线键盘、“USB 有线电量”与充电状态 |
| [05-wireless-resident.png](screenshots/05-wireless-resident.png) | 两款无线设备的常驻图标与电量 |
| [06-matching-mixed.png](screenshots/06-matching-mixed.png) | 混合连接样本下，适配页展示两个无线接收器及两个有效电量 |
| [07-matching-wired-only.png](screenshots/07-matching-wired-only.png) | 只有有线设备时显示接收器提示，不产生有线“电量未知”条目 |

适配页直接注入固定候选结果，随后由实际设置页绘制；它展示给定结果的界面行为，不独立证明 PnP 枚举和候选过滤正确。生产候选过滤由既有 `smart_match_excludes_wired_rainy75_but_keeps_both_wireless_receivers` 与 `smart_match_with_only_wired_rainy75_has_no_receiver_even_before_a_reading` 等回归验证。截图夹具没有访问 HID 设备或启动无线设备采集服务。

使用者已确认完成实机验收；上述图片不替代实机证据，也不据此新增逐场景实机通过声明。Win32 故障注入和完整 CI 数量沿用已归档验证记录，没有将截图导出次数累加到 2401 项。

## 复现

需要 Windows x64、PowerShell 7、Rust stable、Visual Studio C++ 构建工具与 Windows SDK。在包含源码提交的仓库运行：

```powershell
pwsh -NoProfile -File <材料目录>\render-screenshots.ps1 -RepoPath <仓库路径>
```

脚本创建独立 detached 工作树，在其中加入仅用于导出的测试夹具与合成设置页状态，串行编译后仅显式运行该测试。采用完整长路径 TEMP/TMP 和临时 DAOZAI_DATA_DIR。结束时只清理本次注册、路径及 HEAD 均经核对的临时工作树，不切换或合并现有分支。构建缓存与执行日志保留在临时工作树的同级目录；原始日志可能包含开发机路径，不属于公开投稿材料。

源码基础是原提交，截图夹具和设置页合成注入只存在于临时工作树；投稿分支本身不增加这部分测试代码或提交。字体、Rust 工具链和渲染环境变化可能改变图像哈希，哈希用于校验本次交付图片。

## 公开材料与许可

本目录不含安装包、个人配置、授权、真实实例路径、序列号、账户或原始私人日志。所有新增材料按仓库 MIT 许可提供；图片使用仓库原有界面与素材，没有引入第三方素材。

提交署名已规范为 GitHub 账号。截图生成及既有运行代码验证发生在署名调整之前，所用源码树与当前验证提交的树相同；署名调整没有改变运行代码。
