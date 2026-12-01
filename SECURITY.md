# 安全策略 / Security Policy

FreeDrop 在局域网里直接收发文件、共享剪贴板，安全问题对它很重要。

## 报告漏洞

**请不要开公开 issue。** 请用 GitHub 的私密漏洞报告：在仓库的 **Security → Report a vulnerability** 提交。
只有维护者能看到，修复发布后再公开。

*Please do not open a public issue. Use GitHub's private vulnerability reporting
(Security → Report a vulnerability) instead.*

报告里最好包含：受影响的平台和版本（或提交号）、复现步骤、你认为的影响。
我们会尽快确认收到；这是业余项目，没有固定的响应时限，但安全问题会优先处理。

## 特别关心的范围

- 未配对或未获允许的设备能连上、能发东西、能拿到剪贴板内容；
- 绕过三档可见性（例如在 `off` / `mine` 模式下被陌生人发现或跟踪）；
- 配对码、knock、组密钥相关的密码学问题；
- 接收文件时的路径穿越、覆盖已有文件、写到下载目录之外；
- 远程触发的崩溃或资源耗尽。

已知的限制写在 `docs/PROTOCOL.md` 的“安全考虑与已知限制”里，那里列出的问题不需要单独报告（当然欢迎提出改进办法）。

## 支持的版本

项目还在早期，只有 `master` 分支的最新代码会收到修复。
