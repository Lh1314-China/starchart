# 星图 StarChart · 桌面端

> 第二期交付：**A3 正式（多会话 + Markdown + 消息落库）· M2 档案库 · M3 检索（B1 四源）· M4 策划书 · M5 打包**
> 交付人：寒 · 日期：2026-12-09
> 上位文档：[星图-桌面端规划书](../星图-桌面端规划书.md) · [星图-任务分解与派工单](../星图-任务分解与派工单.md) · [设计文档整合说明](../星图-设计文档/整合说明.md)

---

## 0. 这一轮做了什么（对照规划书 §11 里程碑）

| 任务 | 状态 | 说明 |
|---|---|---|
| A1 脚手架 | ✅（上轮） | Tauri 2.13 + React 19 + Vite 8 + TS；SQLite；窗口 1200×800（最小 900×600） |
| A2 多模型适配层 | ✅（上轮） | OpenAI 兼容 + Anthropic；SSE；重试/超时；key 只进 Windows 凭据管理器 |
| **A3 会话正式** | ✅ | 多会话（新建/重命名/删除/搜索）+ Markdown 渲染（GFM + 代码高亮 + 复制）+ 消息落库（messages.session_id） |
| **M2 档案库** | ✅ | projects / notes / sources / plans / documents 的 IPC + 页面（增删改查、列表、搜索、软删） |
| **M3 检索** | ✅ | B1 四源（PubMed E-utilities / Europe PMC / ClinicalTrials.gov v2 / OpenAlex）+ SearchHit 八字段 + HitSidecar + 证据清单（conclusion 恒 null）+ 结果存入 sources |
| **M4 策划书** | ✅ | B3 三套模板 + 分步提问（skipWhen / downgrade）+ LLM 生成 + 存 documents + 导出 md |
| **M5 打包** | ✅ release exe | release exe 可启动（内嵌前端，实测 URL=`http://tauri.localhost/`）；官方 NSIS 安装包因 GitHub 受限列为遗留项；备用安装包 2.57MB 已产出（安装执行未验证） |
| **数据库迁移** | ✅ | schema v1 → v2：**只加表/加列，不删数据**（sessions、messages.session_id、search_cache），真实 v1 库迁移测试通过 |
| **接入层 v3** | ✅ | 新增「接入」页：4 个免费源（Crossref/arXiv/Semantic Scholar/DBLP）真适配器 + 6 个付费/授权源「申请 + 存凭据」通道 + RIS/BibTeX 导入（biblib 解析，DOI 去重） |

---

## 1. 仓库路径与目录树

仓库路径（示例）：

```
<你的工作目录>/starchart
```

```
starchart/
├─ src/                              # 前端（React + TS）
│  ├─ pages/
│  │  ├─ ChatPage.tsx                # A3：会话侧栏 + 流式对话 + Markdown
│  │  ├─ SearchPage.tsx              # M3：检索 + 覆盖表 + 证据清单 + 存入档案
│  │  ├─ ArchivePage.tsx             # M2：项目/笔记/资料/计划/文档 CRUD + 全局搜索
│  │  ├─ PlanPage.tsx                # M4：模板 → 分步提问 → 生成 → 存文档 → 导出 md
│  │  ├─ IntegrationsPage.tsx        # v3：接入页（免费源/付费申请/凭据/启停/测试连接/导入入口）
│  │  └─ SettingsPage.tsx            # key / base URL / 模型覆盖 / 日志
│  ├─ components/
│  │  ├─ Markdown.tsx                # react-markdown + GFM + 代码高亮 + 复制按钮
│  │  ├─ MessageBubble.tsx
│  │  └─ ErrorBanner.tsx
│  ├─ stores/{chat,providers}.ts     # 会话/消息、厂商 key/模型
│  ├─ templates/*.json               # B3 三套模板原样拷贝
│  ├─ types.ts / lib/ipc.ts          # 全量 IPC 契约（无 key 字段）
│  └─ styles.css
├─ src-tauri/                        # Rust
│  └─ src/
│     ├─ commands.rs                 # 60+ 个 IPC 命令（会话/档案/检索/文档/接入/导入）
│     ├─ integrations.rs             # v3：接入目录（免费/付费/授权/导入）+ 凭据 + 启停
│     ├─ biblio.rs                   # v3：RIS/BibTeX 导入解析（biblib，MIT OR Apache-2.0）
│     ├─ vault/
│     │  ├─ mod.rs                   # schema v1→v2 迁移、FTS5、settings
│     │  └─ repo.rs                  # M2+A3+M4 仓储层（SQL 只在这里）
│     ├─ search/                     # M3 检索层
│     │  ├─ mod.rs                   # 并行/超时/总预算/缓存/熔断/聚类
│     │  ├─ types.rs                 # SearchHit 8 字段 / HitSidecar / 证据清单类型
│     │  ├─ pubmed.rs europepmc.rs clinicaltrials.rs openalex.rs
│     │  ├─ crossref.rs arxiv.rs semanticscholar.rs dblp.rs   # v3 扩展免费源
│     │  ├─ evidence.rs              # 纯函数：证据清单 + Markdown 渲染
│     │  └─ util.rs                  # 限速/重试/脱敏/snippet 截断
│     ├─ provider/ net/ secret/ ...  # 上轮 A2
│     └─ tests? → src-tauri/tests/
│        ├─ provider_adapters.rs     # 10 个集成测试（本地假厂商）
│        ├─ search_parsers.rs        # 23 个集成测试（B1 真实 fixture + 断网场景）
│        ├─ search_extended.rs       # 20 个集成测试（v3 四源 fixture + 假服务端）
│        ├─ real_network.rs          # 四源真实联网冒烟（#[ignore]，手动跑）
│        ├─ fixtures/b1/*.json       # 与设计文档 samples 逐字节一致
│        ├─ fixtures/extended/*      # v3 四源真实响应裁剪/契约样例
│        └─ fixtures/import/sample.ris  # RIS 导入样例（3 条）
├─ scripts/
│  ├─ mock-openai-server.mjs         # 离线厂商模拟（6 种错误模式）
│  └─ build-installer.ps1            # 备用 NSIS 打包（上游 NSIS 3.13）
├─ packaging/nsis/StarChart.nsi      # 安装包脚本（currentUser、静默安装、卸载项）
├─ docs/
│  ├─ 接口对齐记录.md                 # 对 B1/B2/B3 的对齐决策 + 已知偏差
│  └─ screenshots/                   # 本机实测截图
└─ README.md
```

---

## 2. 环境要求

| 项 | 要求 | 本轮实测 |
|---|---|---|
| 系统 | Windows 10/11（WebView2） | Windows，WebView2 158.x |
| Node.js | ≥ 20 | v26.13.0 |
| pnpm | ≥ 9 | 10.34.9 |
| Rust | ≥ 1.77 | 1.100.1 |
| C 工具链 | MSVC Build Tools（推荐）或 MinGW-w64 | MinGW-w64 GCC 15.2 |
| 打包（可选） | NSIS 3.13（备用路径） | 上游 NSIS 3.13 |

---

## 3. 启动命令

```bash
cd starchart
pnpm install
pnpm tauri dev
```

- 数据目录默认 `%APPDATA%\com.starchart.desktop`；可用 `STARCHART_DATA_DIR` 覆盖。
- 离线验收：`node scripts/mock-openai-server.mjs`，然后把 DeepSeek base URL 改成 `http://127.0.0.1:8787/v1`、key 随便填。
- 老库升级：v1 库首次启动自动迁移到 v2（日志会打印 `数据库 schema 迁移：v1 -> v2`），**不删数据**。

---

## 4. 验收步骤

### 4.1 A3 会话

1. 对话页左侧：新建会话 → 发送消息 → 流式回复（Markdown 渲染；代码块右上角「复制」）。
2. 会话标题在首条消息后自动取前 30 字；点「重命名」可改；「删除」软删。
3. 左侧搜索框输入消息正文关键词 → 会话按标题/消息内容命中。
4. 刷新/重启后会话与消息仍在（SQLite `sessions` / `messages.session_id`）。
5. `cargo test --lib` 中 `vault::repo::tests::session_and_message_roundtrip` 覆盖落库往返。

### 4.2 M2 档案库

1. 档案页五个 tab：项目 / 笔记 / 资料 / 计划 / 文档。
2. 新建项目 → 新建笔记（Markdown 预览、置顶、编辑、删除）→ 新建计划（优先级/状态切换）→ 文档预览/导出/删除。
3. 每类列表有搜索框；页面右上「全局搜索」跨五类返回命中数。
4. 删除项目会级联软删其下笔记/资料/计划/文档（`deleted_at`）。
5. 资料来自 M3 检索「存入档案库」；同 DOI 重复存入自动跳过。

### 4.3 M3 检索（真实联网，已实测）

1. 检索页输入问题（如 `pembrolizumab non-small cell lung cancer`），勾选源，开始检索。
2. 结果区必须同时展示：
   - **覆盖表**：每源状态（正常/该源 0 条/超时/限流/需要 key/接口结构变化/网络不可达/仅补字段）、命中数（源不给总数时显示 —）、取回数、用时、备注；数字来自各源回报，不重算。
   - **合计命中 vs 合并后篇数** 两个不同数字。
   - **最接近的 3 条**：每条有「像在哪」（≥2 条字段级事实）与「不像在哪」（≥1 条）。
   - **没查的源**（12 项）：缺什么、怎么补。
3. 撤稿条目显示红色「已撤稿」。
4. 「把结果存入档案库」→ 档案页「资料」可查；同 DOI 不重复。
5. 检索配置：NCBI tool/email、OpenAlex key（可选，key 存凭据管理器）；不配 OpenAlex key 时显示「仅补字段」，不计入命中数。
   - **PubMed 宽松模式**：首轮 0 条时自动去掉低权重概念（in vivo / in vitro / ex vivo / car-t / liver）重查一次；覆盖表标「宽松模式」，note 写清「首轮 0 条、去掉哪些词、放宽后 query」，命中数取放宽后真实值。
6. 降级验收：断网后重试 → 四源各自标 `网络不可达/超时`，清单仍生成且「没查的源」写明原因与恢复方式（本机实测过一次 Europe PMC 超时而其余源正常）。

### 4.4 M4 策划书

1. 策划页选模板（科研立项 / 技术方案 / 产品策划）。
2. 六步分步提问：每步字段带 help / placeholder / 可跳过说明 / 降级策略；答不出可点「跳过 / 待补」，预览中标黄。
3. 「生成策划书」→ 走 Rust 侧流式对话（key 不出前端），生成 Markdown 实时渲染。
4. 「存入档案库」→ documents 表；页面下方列出已保存文档，可预览、导出 md（写到 `<数据目录>/exports/`）、删除。
5. 本机实测：生成 → 保存 → 导出 `.md` 文件成功。

### 4.5 M5 打包

**验收口径（第二期调整）**：以「release 可执行文件存在且能启动」为通过；官方 NSIS 安装包因本机 GitHub 不可达列为**遗留项**（安装包脚本与备用产物已就绪，待真实网络/真实桌面复验）。

**本轮已实测通过：release exe 启动**

```powershell
pnpm tauri build --no-bundle
# 产物：src-tauri/target/release/starchart.exe（6.78 MB，内嵌前端资源）
```

启动验证（本机用交互式计划任务 + WebView2 CDP）：
- 进程窗口标题「星图 StarChart」；
- WebView 页面 URL 为 `http://tauri.localhost/`（**内嵌资源**，不依赖 Vite dev server）；
- 应用日志：`星图启动 version=0.2.0`、`数据库就绪（schema v2）`；
- 页面导航与厂商列表正常渲染（截图 `docs/screenshots/09-release-exe启动.png`）。

**遗留项：官方 NSIS 安装包**

```bash
# 正常网络下执行；本机因 GitHub 不可达在「下载定制 NSIS」一步失败
pnpm tauri build
# 预期产物：src-tauri/target/release/bundle/nsis/StarChart_0.2.0_x64-setup.exe
```

**备用安装包（已产出，可复现，未做安装执行验证）**

```powershell
powershell -ExecutionPolicy Bypass -File scripts/build-installer.ps1 -Makensis "C:\path\to\makensis.exe"
# 产物：src-tauri/target/release/bundle/nsis/StarChart_0.2.0_x64-setup.exe（2.57 MB）
```

说明：安装到 `%LOCALAPPDATA%\StarChart`、创建快捷方式、写 HKCU 卸载项、检测 WebView2、支持 `/S`。**本机环境禁止执行 NSIS 安装器**（连 hello-world 最小样例也挂起），安装/卸载需真实桌面复验；正式发布建议正常网络下用官方 `pnpm tauri build`。
### 4.6 安全验收（不变）

1. 日志 / 数据库 / 前端里搜不到任何明文 API key（本机已用 mock key 反查）。
2. OpenAlex key 同样只存 Windows 凭据管理器。

### 4.7 接入层 v3（免费源 + 导入）

1. 「接入」页每源一张卡：名称 / 类型（免费·付费·机构授权·本地导入）/ 说明 / 申请或文档入口 / 凭据类型 / 状态 / 测试连接 / 启停。
2. 免费源（Crossref、arXiv、Semantic Scholar、DBLP）已接真适配器：检索页勾选后参与并行检索，产出 `SearchHit` 8 字段 + sidecar。
   - 无 key 的源直接可用；Semantic Scholar 可选填 `S2_API_KEY` 提高配额（不填走共享池，可能 429，界面如实标「被限流」）。
   - 点「测试连接」会真发一次 limit=1 的轻量查询并显示延迟/条数。
3. 付费/授权源（Embase、Scopus/WoS、CNKI/万方/维普、Cochrane、ASCO/ESMO、AdisInsight/Cortellis）本轮只做「去申请 + 填凭据」，适配器标 `adapter_ready=false`；「检查凭据」只验证凭据是否已保存。
4. 凭据统一存 Windows 凭据管理器（`secret` 模块），key 不进日志、不进前端状态、不进数据库。
5. 导入文献：档案库 → 资料 → 「导入文献（RIS / BibTeX）」，选项目后选文件；解析用 `biblib`（MIT OR Apache-2.0），写入 `sources` 并按 DOI 去重（无 DOI 的按 PMID / 标题+年 批内与库内去重）。
6. 本机实测：接入页 11 张卡正常；Crossref「测试连接」✓（约 1.1s）；RIS 样例导入 3 条 → 重复导入 0 新增/3 重复；GBK 样例导入 1 条且中文标题正常；检索页 6 源合并 raw=99。

---

## 5. 测试命令与实测结果

```bash
cd src-tauri
cargo test                                   # 全部 Rust 测试
cargo test --test provider_adapters          # A2 集成测试
cargo test --test search_parsers             # M3 fixture 测试（B1 检查表 §10）
cd ..
pnpm typecheck                               # TS 类型检查
pnpm build                                   # 前端构建
```

本轮实测（2026-12-09，本机）：

| 项 | 结果 |
|---|---|
| `cargo test` | **70 单元 + 10 provider 集成 + 20 search_extended 集成 + 23 search_parsers 集成 = 123 passed / 0 failed**（另有 2 个 `real_network` 冒烟测试标 `#[ignore]`） |
| `pnpm typecheck` | ✅ 通过 |
| `pnpm build` | ✅ 通过（dist ≈ 638 kB JS / 20.5 kB CSS） |
| B1 fixture 完整性 | 7 个 JSON 与设计文档 `samples/` SHA256 逐一相同 |
| 真实联网检索（B1 四源） | ✅ PubMed/Europe PMC/ClinicalTrials.gov/OpenAlex(enrich) 实际返回并渲染证据清单 |
| 真实联网检索（v3 扩展源） | ✅ Crossref（9,446,397 命中/20 条，1.3s）、arXiv（142,070 命中/20 条）；Semantic Scholar 共享池 429（如实标「被限流」）、DBLP 被反爬挑战拦（如实标「接口结构变化」） |
| 扩展源合并检索 | ✅ 6 源（B1 四源 + Crossref + arXiv）real 合并 raw=99，覆盖表 6 行 |
| A3 落库 | ✅ 重启后会话/消息恢复 |
| M2 CRUD | ✅ 项目/笔记/计划创建、列表、搜索通过 |
| M4 | ✅ 生成→documents→导出 md 文件 |
| v3 接入页 | ✅ 11 张卡（4 免费 / 6 付费授权 / 1 导入）；Crossref 测试连接 ✓ 1.1s |
| v3 导入 | ✅ RIS 样例 3 条入库；重复导入 0 新增 / 3 重复 |
| M5 | ✅ release exe 实测可启动；官方 NSIS 安装包为遗留项；备用安装包 2.57MB（<15MB，安装执行未验证） |

---

## 6. 架构与关键实现

### 数据层（schema v2）

```
v1（已有）projects / notes / sources / plans / messages / documents / settings + FTS5
v2（本轮迁移，只加不删）
  + sessions(id, title, provider, model, project_id, created_at, updated_at, deleted_at)
  + messages.session_id（ALTER TABLE ADD COLUMN）
  + search_cache（检索缓存表，键 = source + 归一化检索式 + 时间窗）
```

- 迁移按 `PRAGMA user_version` 分级：v0→v1（新库/旧占位库）、v1→v2（真实升级）；release 版遇到 v0 旧库仍要求 `STARCHART_ALLOW_DB_RESET=1` 才允许重建。
- `vault/repo.rs` 是唯一写 SQL 的地方；命令层只调仓储方法。
- 软删统一 `deleted_at`；查询全部过滤 `deleted_at IS NULL`。

### A3 消息落库

`chat_stream` 命令新增 `sessionId`：
- 发请求前落 user 消息（并自动命名会话）；
- 流结束按 `ok / cancelled / error` 落 assistant 消息（含已生成的部分内容与 token 用量）；
- 前端流结束后从 DB 重新加载，保证界面与库一致。

### M3 检索层（B1）

```
searchAll（四源并行，各自超时 + 总预算 25s）
  → 每源限速（PubMed 3/s、EPMC 1/s、CT 5/s、OpenAlex 1/s）
  → 重试（仅超时/5xx/429，1s→3s ±20% 抖动，429 优先 Retry-After）
  → 归一化 SearchHit（8 字段）+ HitSidecar
  → 聚类（doi > pmid > nctId > 标题+年）
  → buildEvidenceReport（纯函数；conclusion 恒 null；数字只搬 coverage）
  → renderEvidenceReport（Markdown，结论留空）
```

- OpenAlex 无 key = `enrich-only`：只按 DOI/PMID 补引用数与撤稿标记，**不计入命中数**、状态标 `enrich`。
- 单源失败不影响其它源；总预算用完时未完成源补 `timeout` 状态。

### M4 策划书

- 模板 JSON 原样来自 B3；前端按 `template.d.ts` 结构渲染。
- 生成走既有 `chat_stream`（key 仍在 Rust），前端累积 delta 得到 Markdown；保存到 `documents`，导出写到 `<data>/exports/`。

### 接入层 v3（免费源 + 导入）

```
integrations.rs         接入目录：免费 4 / 付费授权 6 / 导入 1；启停存 settings（integration.<id>.enabled）
  → search/{crossref,arxiv,semanticscholar,dblp}.rs  每个源一个适配器（SearchHit 8 字段 + sidecar）
  → SearchService::search  并行扇出（B1 四源默认；扩展源检索页勾选后加入，总预算 25s→45s）
  → biblio.rs             RIS/BibTeX → ImportCandidate（biblib，MIT OR Apache-2.0，仅开 ris+bib feature）
  → vault/repo.rs::import_sources  写入 sources，DOI 优先去重（无 DOI 用 PMID / 标题+年）
```

- 凭据：`secret`（Windows 凭据管理器）统一保存；`list_integrations` 只回 `credentialConfigured`，不回 key。
- 付费/授权源本轮 `adapter_ready=false`：只做申请入口 + 凭据保存；「检查凭据」不承诺联网可用。
- `biblib` 未启用其 `dedupe` feature（避免引入 rayon/strsim 等重依赖）；去重使用 B2 的 DOI 唯一索引 + 归一化键，语义更可预期。

---

## 7. 已知问题（照实）

1. **M3 检查表尚有未闭合项**（不影响一票否决 6 条）：
   - 解析异常样本未落盘（检查表 §8「保存 1 条/源/次」）——只在日志记 `parse_failed:N`；
   - `X-RateLimit-Remaining/Reset` 写进 `SourceStatus.note` 而非独立字段；
   - PubMed 无 NCBI api_key 通道（固定 3 req/s）；
   - OpenAlex enrich 受 15s 预算限制，单次最多约 14 条；
   - 检索缓存目前是**进程内内存缓存**，未写 `search_cache` 表（表已建，A4 接）；
   - 未做真实网络下的限速/熔断压力测试（fixture + 一次真实联网冒烟）。
2. **【遗留项】官方 NSIS 安装包**：`pnpm tauri build` 的 NSIS 步骤需从 GitHub 下载定制 NSIS + nsis_tauri_utils，本机 GitHub 不可达。第二期验收已按「release exe 可启动」通过；已另用上游 NSIS 3.13 产出等价安装包（2.57MB）待真实桌面复验；正式发布请正常网络跑官方命令。
3. **SQLCipher 加密未做**（A4）：数据库仍是明文 SQLite。已按预审建议把时间类型保持 INTEGER ms、表结构对齐 B2。
4. **恢复/彻底清除 UI 未做**（A4）：目前删除=软删，`deleted_at` 已写；30 天恢复与覆写+VACUUM 属 A4。
5. **检索结果不跨页持久**：切到别的页面再回来结果会清空（数据未落库；重新检索或先存入档案）。
6. **对话不跨会话串模型**：会话记录 provider/model，但对话页切换厂商不影响历史消息（符合 A3 要求）；生成策划书用当前选中模型。
7. **CSP 暂关**；无系统代理设置 UI；日志无轮转；非 Windows 无 keychain —— 均与上轮相同，A7/A8 处理。
8. **AI 生成内容质量**取决于所选厂商与模型；策划书模板问答逻辑在前端，未做“追问一次”自动重试（`ask` 降级目前是提示 + 手动跳过）。
9. **M2 全局搜索用 LIKE**（FTS5 表存在但查询层暂未接 FTS，中文 LIKE 可用；A4 接 FTS5 后可提速）。
10. **文档导出**写到数据目录 `exports/` 并弹窗显示路径，未做系统“另存为”对话框。
11. **Semantic Scholar 共享池限流**：无 key 时本机实测持续 429（已如实显示“被限流”并提示可配 `S2_API_KEY`）；真实配额取决于你的 IP/网络。
12. **DBLP 反爬**：本机请求被 DBLP 的 Anubis 反爬挑战拦截（返回 HTML），适配器如实标“接口结构变化”，不伪造 0 条；有浏览器 Cookie/正常网络时通常可用。
13. **扩展源未接时间窗/翻页**：Crossref/arXiv/S2/DBLP 目前单次请求（rows/max_results/h），时间窗过滤与深翻页留后续。
14. **请求头私有实现**：Crossref（UA/mailto）与 S2（x-api-key）需要在 `util::send_with_retries` 之外发请求，各自复制了重试语义；后续可给 util 增加 headers 参数统一。
15. **导入编码**：UTF-8 失败自动按 GBK 解码（encoding_rs，GBK 文件实测可导入中文标题）；GB18030 四字节 / UTF-16 未覆盖，会以 `utf-8(lossy)` 兜底并在结果里标出编码。
16. **biblib feature 取舍**：只开 `ris`+`bib`，未启用其 `dedupe`（会带 rayon/strsim）；去重用 B2 DOI 唯一索引 + 归一化键，注释已写明理由。

---

## 8. 与设计文档的偏差 / 等确认（详见 `docs/接口对齐记录.md`）

1. **gap-6**：B2 无 app 级配置表，仍用 `settings` 表存 provider 配置（不存密钥）。
2. **gap-7**：B3 `ModelOverride.enabled=false` 隐藏单条内置模型未实现（当前覆盖=整表替换）。
3. **A3 会话表**是 B2 之外的扩展（B2 只有 messages.project_id/parent_id）：为保证「多会话」新增 `sessions` 表 + `messages.session_id`。**请确认是否合入 B2 schema**（v2 迁移已按「只加列」实现，回退只需忽略新表）。
4. **检索层与档案库的时间转换**：`SearchHit.retrievedAt`（RFC3339）写入 `sources.fetched_at`（INTEGER ms）已实现（预审 §P1 闭合）。
5. **M3 失败源文案**：B1 要求失败源也出现在覆盖表；本实现把失败源状态+恢复方式放覆盖表 note，另在「没查的源」里补「本次未查成」条目。请确认这样是否满足「未查清单」语义。
6. B1 §3.4 要求 X-RateLimit 信息「界面上能告出几点恢复」：当前只有 OpenAlex enrich 的 Retry-After 会显示，独立字段待补。

---

## 9. 沙箱复现环境说明（仅本机，不属产品）

本轮继续使用仓库外工具链（`../.toolchain`）：Rust 1.100.1 GNU + MinGW-w64 GCC 15.2 + crates 本地代理 + NSIS 3.13。

关键点（前轮排查过，勿踩）：

1. `PATH` 里 **mingw64\bin 必须在 rust\bin 之前**（否则 gcc 的 cc1 加载旧 DLL 静默挂）。
2. `TEMP`/`TMP` 必须指向可写目录（本机默认 `%TEMP%` 对编译进程不可写）。
3. PowerShell 5.1 读 BOM-less UTF-8 脚本中文会乱码：仓库内 `.ps1`/`.nsi` 用 ASCII 或带 BOM。
4. 窗口验证需要交互桌面：本机用计划任务拉起 + WebView2 `--remote-debugging-port=9222` + CDP 驱动。

你的机器不需要这一节。

---

## 10. 开源协议

MIT License（见仓库根目录 `LICENSE`）。

## 11. 检索词（Keywords）

**中文**：科研、文献检索、证据清单、多模型、桌面端、研究助理、文献管理

**English**：research, academic, literature-review, pubmed, europe-pmc, clinicaltrials, openalex, crossref, arxiv, semantic-scholar, dblp, evidence, llm, multi-model, deepseek, tauri, desktop

**GitHub topics 建议**：`research-tool` `literature-search` `pubmed` `tauri` `desktop-app` `llm` `academic-research` `evidence-based`
