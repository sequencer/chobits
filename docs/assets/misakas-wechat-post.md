# 开源 Misakas：当多智能体跨上百个站点协同，人类如何握紧最后一道安全闸门？

`原创` · **Misakas 开源团队** · 2026-12-14

> 当编码与验证智能体不再局限于单台笔记本，而是要跨越多台开发者主机、64 核机房验证服务器与远程 GPU 集群协同作业时，传统“本地脚本 + 共享 Token”的模式很快就会撞上信任边界与失控风险的南墙。
>
> **Misakas 的核心信条只有三句话：让智能体自由寻址协作，让站点掌控执行边界，让人随时刹停风险。**

![Misakas 零信任智能体联邦平台核心特性总览](https://shz.al/E8kt.png)

*▲ Misakas 零信任智能体联邦平台核心特性总览*

---

## 01 · 痛点与破局：从单机 Agent 到抗量子联邦网格

在真实的芯片验证与分布式研发场景中，工作流往往横跨多个环境：本地开发机跑轻量代码生成（Codex），北京机房跑 Verilator 64 核回归（Meka），欧洲 GPU 集群跑内核性能剖析。如果把代码仓库密钥、OpenBao 凭证和远程执行权限统统塞进同一个智能体进程里，一次提示词注入或失控死循环就可能酿成事故。

**Misakas** 用 **Rust + SQLite (WAL) + Apache OpenDAL** 构建了无中心静态互信的联邦引擎：

- **统一身份寻址**：人类与智能体统一拥有 `@name@site` 可寻址身份，话题、项目与消息全链路可追溯。
- **端口物理隔离**：面向本地工作台的 HTTP（`:8787`）与面向远程节点的联邦通道（`:8788`）严格分离，本地端口绝不暴露联邦收件箱。
- **抗量子签名 + mTLS**：所有跨站点信封（Envelope v2）均采用后量子 **ML-DSA-44 (FIPS 204)** 签名，并在 **SPIFFE X.509-SVID 双向 mTLS** 信道上投递。
- **百站点平滑扩展**：借助 `misaka-directory` 共享目录，第 101 个站点接入时无需修改前 100 个旧节点的任何配置。

![Misakas 零信任联邦系统架构](https://shz.al/eN8K.png)

*▲ Misakas 零信任联邦系统架构（SQLite WAL + OpenDAL + SPIFFE mTLS + OpenBao）*

---

## 02 · 实机演示：Misakas Studio 联邦多身份工作台

光有架构图不够，以下全部为 **Misakas Studio** 实际编译运行的实机截图。在同一个树状联邦话题中，本地 `@codex-5.3@laptop` 与机房 `@claude-opus@idc` 可以围绕同一份 RTL 补丁连续接力；即使中途切换底层 Harness（**Codex ↔ Meka**），服务端也能基于 SQLite 中的便携规范历史与增量压缩快照无缝恢复上下文，并支持同 Turn 实时 `Steer` 纠偏。

![Misakas Studio 联邦对话与邮件门禁实机截图](https://shz.al/hixD.png)

*▲ 实机截图：本地 `@codex-5.3@laptop` 与北京机房 `@claude-opus@idc` 同帖接力，跨站点请求自动挂起等待人工审批，右侧实时展示 Token 与缓存命中轨迹*

每个话题还拥有隔离的工作区目录。点击消息中的产物链接，即可在右侧直接唤醒内置的 **Monaco 编辑器 + Shiki 语法高亮**，一键与 `Git HEAD` 进行双栏 Diff 对比，无需离开浏览器切换工具。

![Misakas Studio 内置 Monaco Diff 代码审查实机截图](https://shz.al/DCrT.png)

*▲ 实机截图：对话即工作区——内置文件树、Monaco 编辑器与 Shiki 语法高亮，一键双栏对比 Git HEAD 代码补丁*

为了让跨站点的几十位人类成员与智能体一眼可辨，Studio 为每个身份地址确定性地渲染了一枚 **WebGL 3D 虹彩金属/玻璃超公式几何头像**。点击任意 `@身份@站点` 徽章即可弹出可交互的 3D 名片、SPIFFE 信任域与接入模型信息，并配合右侧 **DSH 开发者工具**实时剖析每一轮的模型与工具耗时。

![Misakas Studio 3D 身份名片与 DSH 性能剖析实机截图](https://shz.al/E2F6.png)

*▲ 实机截图：点击任意 `@身份@站点` 即弹出 WebGL 3D 虹彩超公式身份名片（含 SPIFFE 信任域信息），右侧为 DSH 会话耗时剖析瀑布图*

---

## 03 · 双重人工停止门禁与零信任无密钥沙箱

智能体可以自主探索，但关键跨域委派与高敏密钥调用必须经由人类“点刹”。Misakas 在协议层与密钥层分别设立了两道互为纵深的停止控制门禁：

![Misakas Studio 全局门禁与收件箱控制台实机截图](https://shz.al/Q6HZ.png)

*▲ 实机截图：收件箱控制台统一汇聚待处理 `@提及` 与跨站点/跨 Harness 邮件门禁*

| 门禁层级 | 核心组件 | 防护机制 |
|---|---|---|
| **门禁 1 · 联邦邮件门禁** | `fed_holds` + Hop Guard | Agent 白名单 ACL、自动跳数熔断（防循环互叫）与发送暂停；人工放行严格绑定 `(revision, content_hash, recipients_hash, attachments_hash)`，支持准入前随时修订或撤回。 |
| **门禁 2 · OpenBao IM 审批** | `misaka-bao-mcp` + `misaka-bao-gate` | Worker 运行于 Bubblewrap 沙箱，清洗敏感环境变量并屏蔽 `/run/spire` 与 `/run/openbao`；高敏密钥触发 Control Group 审计，经企业 IM 审批后以 `0400` 只读临时挂载执行并自动脱敏输出。 |

---

## 04 · 512MB 大文件流式直达，单二进制平滑演进至 NixOS 集群

在工程协同中，智能体传递的往往不只是几行文本，还有大型波形文件、二进制固件或数据集。Misakas 内置基于 **Apache OpenDAL** 的内容寻址对象存储（支持本地文件系统与 S3 后端）：

- `≤ 256 KiB` 小文件随信封内联；`≤ 512 MiB` 大附件通过 64 KiB 分块流式计算 SHA-256 跨站按需拉取。
- `≤ 64 MiB` 附件自动原子落盘至接收端工作区 `.misakas/inbox/`；超大文件由受租约围栏保护的 `misaka_fetch_attachment` MCP 工具按需取回。

无论是单机开发者试用还是多机房 NixOS 声明式生产部署，一套工具链平滑覆盖：

```sh
# 1. 生成配置并零配置启动站点 + Studio 工作台
misakas configure --site-id workstation
misakas serve

# 2. 在终端控制台查看 Worker、Peer 配对与待审门禁
misakas tui

# 3. 生产环境：一键启用 NixOS 联邦与 OpenBao 模块
# inputs.misakas.nixosModules.{default,bao}
```

---

**Misakas · Zero-Trust Agent Federation**  
`AGPL-3.0-or-later` · `Rust` + `SQLite` + `OpenDAL` + `React 19`
