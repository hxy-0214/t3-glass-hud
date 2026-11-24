# T3 Glass HUD

运行在 Windows 上的桌面悬浮挂件，自动跟随当前 T3 对话，显示上下文占用率、输出速率、吞吐曲线和周剩余额度。

收起时是直径 54 DIP 的磨砂圆环，点击展开为 352 × 188 DIP 面板（左栏 140 DIP、右栏 212 DIP）。再次点击或按 `Esc` 收起，按住拖动即可调整停靠位置。

![收展关键帧与边缘绕行效果](docs/preview-morph.png)

![六种状态配色与低额度预警](docs/preview-states.png)

## 快速开始

在 [Releases](https://github.com/hxy-0214/t3-glass-hud/releases) 下载 `t3-glass-hud-v1.9.1-win-x64.zip` 解压，或直接克隆仓库后双击 [启动玻璃挂件.cmd](启动玻璃挂件.cmd) 即可启动。

右键系统托盘图标可以切换“吸附 T3 窗口”或“全局桌面置顶”，也可以重置窗口位置。双击 [关闭玻璃挂件.cmd](关闭玻璃挂件.cmd) 会一并退出挂件和本地遥测服务。

运行环境要求：Windows 10/11 x64（Windows 11 Build 22000+ 启用原生 Composition 磨砂，旧版系统回退传统 Acrylic）、Python 3.11+ 以及 Microsoft Edge WebView2 Runtime。运行时安装文件与配置保存在 `%USERPROFILE%\.t3-glass-hud\`。

## 界面与读数说明

| 区块 | 说明 |
| --- | --- |
| 圆环与面板 | Windows 11 下收起圆球和展开面板共用 `Windows.UI.Composition` 实时磨砂底窗，轮廓采用曲率连续圆角（`R = 28 DIP, smoothing = 0.60`）。Win32 命中区域在可见轮廓外留有至少 2 DIP 透明余量，既保留 GPU 抗锯齿圆角，也能让轮廓外点击直接落到后方窗口。收展由同一时钟的阻尼弹簧驱动，70 ms 过渡为无字胶囊，132 ms 露出表盘和三点指示，330 ms 落位完整面板。 |
| 边缘流光与状态 | 待机、空闲、思考/执行、实时流式、预警、临界六种状态会同步切换边缘流光、上下文圆环、吞吐曲线（含面积填充）、右下折光、状态点和健康周额度条的三色渐变。边缘光沿轮廓绕圈游走并随呼吸改变亮度与向内深度，流式输出时按 `tok/s` 最高加速到 2.2 倍。页面隐藏或开启“减少动态效果”时暂停动画。 |
| 模型与上下文 | 匹配当前 T3 窗口中的对话，展示模型名、执行档位、已用与总上下文以及缓存命中率（`1k` 按 `1,000 token` 计）。 |
| 实时估算 | 对话流式输出正文或可见推理摘要时，每 650 ms 采样一次，用本地 `o200k_base` 分词增量除以对应时间差估算实时 `tok/s`。分词在离线 Web Worker 中完成，异常时自动回退提供方读数并在下次采样重建。 |
| 步骤与整轮读数 | 流式停顿、工具执行或轮次结束后恢复提供方上报读数。鼠标悬停在速率上可以查看 token 数、耗时及计数口径。 |
| 吞吐曲线与统计 | 峰值、加权均速和曲线均按同模型样本计算，历史采用 MonotoneX 样条并按口径分别维护游标；零值、单点和等速阶段保持平直延展，不会塌成单点。 |
| 周额度 | 显示 Codex 和 Antigravity 各分组的剩余周额度。健康额度条随当前状态切换渐变色，剩余 `≤ 15%`（含 `0%`）的分组单独显示暖橙红预警。 |

## 目录结构

| 文件 | 用途 |
| --- | --- |
| [telemetry.py](telemetry.py) / [stream_rate.py](stream_rate.py) | 匹配当前对话，读取 T3 SQLite 与本地增量日志并统计速率 |
| [weekly_quota.py](weekly_quota.py) | 后台拉取并缓存周额度 |
| [server.py](server.py) | 本地鉴权 HTTP 服务、启动包校验、编译与启停命令 |
| [host/T3GlassHud.cs](host/T3GlassHud.cs) / [host/T3GlassHud-win-x64.zip](host/T3GlassHud-win-x64.zip) | WebView2 原生宿主、桌面磨砂底窗、窗口跟随与收展控制 |
| [web/index.html](web/index.html) / [web/styles.css](web/styles.css) / [web/app.js](web/app.js) | 表盘、面板布局、轮廓采样与边缘流光绘制 |
| [DESIGN.md](DESIGN.md) | 视觉规格、六态色板与渲染性能约束 |

## 本地构建与测试

修改宿主 C# 源码后，可以重新编译可执行文件：

```powershell
python -X utf8 server.py build --force
```

运行单元测试和原生玻璃绘制检查（第二条需要在交互式 Windows 桌面上执行）：

```powershell
python -B -X utf8 -m unittest discover -s tests -v
python -B -X utf8 tests/check_native_glass.py
```

## 鸣谢与许可

流式到达时间与最终用量的口径参考了 [vLLM](https://github.com/vllm-project/vllm/blob/main/vllm/benchmarks/lib/endpoint_request_func.py)，本地离线分词使用 MIT 许可的 [gpt-tokenizer](https://github.com/niieani/gpt-tokenizer) 3.4.0（词表许可证见 [web/vendor/gpt-tokenizer.LICENSE](web/vendor/gpt-tokenizer.LICENSE)）。本项目基于 [MIT License](LICENSE) 开源。
