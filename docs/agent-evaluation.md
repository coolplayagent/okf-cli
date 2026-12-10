# Agent 答案质量评测

本文说明模型评测的准备、受限执行、语义评分和产物打包。真实模型运行与离线模拟检查分别记录；后者仅验证工程流程，不代表答案质量。原始 `agent-cli-v1` 保持不变，扩展任务使用 `agent-cli-v2`；增加策略时使用独立协议及报告，保留原始基线。

## 任务与比较范围

v2 保留六个原始场景，明确要求生命周期回答说明 legacy 被排除的原因；新增内容更新后的旧审核、替代概念、紧预算末尾证据、完整无答案和部分回答。跨包冲突、重复来源及缺失索引沿用原场景。v2 共 11 个任务；按任务支持的策略、每组三次重复，共 114 个独立会话。v1 为 66 个会话。

v2 四种基线策略为目录浏览后读取、元数据搜索后读取、索引全文上下文及候选索引上下文。在这些基线中，只有浏览策略可浏览目录，只有元数据策略可执行实时搜索；两个索引策略的读取必须携带 generation。所有策略都可发现绑定，宿主注入固定评估时间及预算，模型不能修改这些参数。

另提供可选 `metadata-explore`：先发现已注册知识包，再使用返回的别名进行实时元数据搜索；允许目录卡片浏览及原文读取。当元数据词未能发现所需候选时，通过目录库存寻找其他文档，避免反复搜索正文词。它不使用索引全文检索，也不能把目录卡片当作正文证据。启用时须在独立协议的 `arms` 中声明并单独报告；原 v2 任务文件及四策略权限不变。

`search` 和带查询的 `context` 使用协议的 `--as-of`；概览、`browse` 和 `read` 不接受该参数，模型须根据已披露元数据判断固定时点的有效期，不能直接套用读取时的实时状态。v2 基线协议每会话最多 12 次 CLI 调用、64 KiB 工具披露和 120 秒，每次扫描最多 1000、候选行最多 10000；具体任务可覆盖限制。披露量计入完整 JSON、stderr 和证据 ID 元数据，见执行说明。

末尾证据任务将每次扫描上限降为 1，其余任务保持协议预算。不同任务的可用策略不同：报告单独给出四策略共同任务的汇总，并按相同任务及重复轮次做两两配对；所有任务汇总仅用于描述各策略自身情况，不能直接据此排名。三次重复不是三个新的独立任务，不能据小样本声称通用准确率或显著性。

## 准备

先构建待测二进制，再准备配置。`plan` 不会启动适配器或模型，但要求配置明确，以便在付费调用前审阅完整运行计划。示例中的模型、版本、价格日期和适配器路径需要替换：

```json
{
  "provider": "YOUR_PROVIDER",
  "model": "EXACT_MODEL_ID",
  "model_revision": "EXACT_REVISION_OR_EXPLICIT_UNAVAILABLE_REASON",
  "sampling": {"temperature": 0, "seed": "unavailable: provider does not expose seed"},
  "price_date": "YYYY-MM-DD",
  "currency": "USD",
  "total_cost_limit": 10,
  "request_cost_limit": 0.05,
  "run_token_limit": 20000,
  "request_output_token_limit": 2000,
  "citation_mode": "evidence-id-v1",
  "retrieval_guidance": false,
  "skill_context": "full",
  "final_reserve_seconds": 10,
  "repeats": 3,
  "schedule_seed": 43,
  "adapter": ["/absolute/path/to/python", "/absolute/path/to/provider_adapter.py"]
}
```

总费用与单请求预留金额必须为正。`run_token_limit` 是整个会话累计输入与输出 token 的上限，包括重复发送的历史；不是单次上下文窗口大小。无法获取的模型版本或采样参数必须写明原因，不能伪装成已固定。

```sh
python scripts/agent_evaluation.py plan target/release/okf target/verification/agent-v2-001 --config /path/to/config.json
```

Windows 使用 `target/release/okf.exe`。输出目录必须不存在。准备结果包含盲测任务、评分表、原始语料、二进制构建信息、二进制/协议/Skill/宿主/适配器文件哈希、完整配置以及确定性打乱的运行顺序。Skill 的全部 Markdown 文件作为相同的静态上下文提供给各策略，不模拟按需加载 Skill 的额外差异。二进制自身的 `source_commit` 与 `source_dirty` 保留在 manifest，不能用宿主仓库 HEAD 代替二进制来源。

新计划会将二进制复制到计划内的 `binary/`，准备语料和运行均使用该副本；`binary-snapshot.json` 记录原路径、副本路径和哈希。复制前后、会话准备前后、模型请求前及 CLI 执行前核对哈希，检测到副本缺失或变化时停止执行并记录 `binary_changed`。不要覆盖计划内副本。这避免了 Cargo 重建覆盖正在使用的路径，但不是操作系统级不可变保护。发生执行偏差的批次应保留原始结果并标明偏差；新机制不追溯修复旧结果。

`--protocol fixtures/evaluation/agent-tasks.json` 可准备 v1；不同协议的结果必须分开报告。准备成功不构成模型评测成功。

## 模型适配器契约

### 检索恢复与答案自检

`metadata-read` 仍只允许元数据搜索和实时读取。新 CLI 的精确查询 `*` 可返回指定知识包/筛选范围内的元数据候选，受原扫描、结果及披露预算限制，不是全文搜索。启用检索提醒时，一次搜索没有新候选便建议使用该查询，避免反复搜索仅存在于正文的词。

独立策略 `indexed-recovery` 首先使用普通路径扫描；只有同一查询、知识包列表和筛选条件的已披露响应包含 `SCAN_LIMIT` 时，才允许通过 `search_mode="candidate"` 再次搜索。宿主将其转换为显式 `--candidate-budget`，保留两次 CLI 调用及其各自成本。缺失索引或未披露的错误不会授权切换。原 `indexed-context` 不支持该字段，仍保留受限基线；新增策略须在独立协议中声明，按任务分别比较。

`answer_review=true` 在模型首次主动提交答案且尚未触发强制收尾时，最多增加一次自检请求，要求逐项核对原问题与已有证据，允许继续检索或确认答案。自检不访问评分文件、不判定事实正确性、不增加 CLI 调用限额；草稿记录于 `answer_review`，额外模型调用计入全部用量。强制收尾时直接跳过，不保证单靠自检即可完成任务。默认 false，实验必须明确记录该选项。

### Codex / ChatGPT 订阅接入

`scripts/codex_agent_adapter.py` 使用已登录 ChatGPT 的本机 Codex CLI，不读取登录密钥，不调用私有接口，也不回退到 API key 计费。当前适配器固定验证 `codex-cli 0.172.0`。参数为 `--codex <原生可执行文件绝对路径> --catalog <冻结模型目录 JSON>`。

模型目录来自本机 `models_cache.json` 的对应模型条目，保留模型指令，显式将 `shell_type` 设为 `disabled`、`apply_patch_tool_type` 设为 null、`experimental_supported_tools` 设为空数组、`supports_search_tool` 设为 false、`tool_mode` 设为 `direct`，用 `model_catalog_json` 配置加载。适配器进一步关闭 shell、浏览器、联网搜索、插件、Apps、图片、子 Agent、hooks、记忆、自动 Skill 注入及项目指令。每次调用在仓库外新建临时目录，忽略用户配置和执行规则，不提供评分路径。事件流一旦出现原生工具调用即判定隔离失败。

每个宿主动作启动新的 Codex 进程，显式重放已经披露的对话；不是复用本次开发会话，也不是让 Codex 直接操作待测仓库。原始 JSONL 事件、线程标识、缓存 token 用量及实际 CLI 版本保存在模型响应中。模型别名不等于固定后端快照；无法取得精确版本时明确标注。

适配器保留 `Reconnecting...` 事件；只有后续出现完成事件、答案与用量记录时才接受该调用。未恢复的重连、终止失败及原生工具调用仍判失败，不能把容量告警直接当成成功，也不能因已恢复告警丢弃有效结果。修复前的失败批次保持原样，重测使用新计划。

订阅配置额外使用：

```json
{
  "billing_mode": "subscription",
  "token_limit_mode": "observed",
  "total_cost_limit": null,
  "request_cost_limit": null,
  "max_model_calls": 30,
  "total_token_limit": 600000,
  "run_token_limit": 200000,
  "request_output_token_limit": 2000,
  "evaluation_kind": "smoke",
  "repeats": 1,
  "sampling": {"reasoning_effort": "low", "temperature": "unavailable", "seed": "unavailable"}
}
```

这段配置需合并提供方、模型标识、适配器 argv 等公共字段。货币费用保留 null，并记录原因；成对报告也不能输出虚构的零费用差异。Codex CLI 未提供本适配器可保证的单请求硬 token 限额，因此 token 上限是**调用后检查、后续停止**的阈值，可能被最后一次请求越过。调用次数在启动前检查，超时终止子进程树；异常用量不会当作零，会停止后续运行。`smoke` 允许一次重复，不能冒充正式三次重复评测。

宿主和本机适配器共享 `deadline_monotonic` 绝对截止时间，版本检查、登录检查、进程启动和模型响应均消耗同一时限；旧请求仍以 `timeout_seconds` 建立截止时间。Windows 宿主在恢复子进程执行前将其加入关闭即终止的 Job，POSIX 子进程继承宿主拥有的进程组；宿主超时会清理整个进程树，不能仅依赖适配器自行退出。超时尝试保留在模型轨迹和调用数中，用量保持未知。

冻结计划会保存评测脚本和适配器源文件、模型目录快照；后续修复代码后，仍可用计划内的快照归档原始失败批次。修改计划本身会使校验失败。

输出预留由配置明确指定。2,000 是短答案任务的试验配置，长答案需另外验证；它会影响收尾预测和返回后用量检查，不是强制模型截断的服务端参数。旧批次使用的 8,000 保持原样，不回算结果。

### 通用 JSON 契约

适配器是受信任的模型接入程序，不是授予 Agent 的 shell。通用接口不绑定模型供应商；仓库提供上述 Codex 接入，不内置付费 API 凭据。适配器通过 stdin 接收一个 UTF-8 JSON 请求，stdout 返回一个 JSON 响应；日志写 stderr。每次请求重新启动适配器，全部对话历史由宿主显式提供。

请求格式 `okf-model-adapter-v1` 包含 provider、model、model_revision、sampling、messages、remaining_total_tokens、max_output_tokens、max_cost、currency。messages 的 content 是结构化 JSON，适配器需保持其内容，可序列化为模型输入文本。系统消息提供工具字段与策略，用户消息只有题目；没有评分答案、语料文件或本地运行目录。模型必须返回且只返回一个 action：

```json
{"tool":{"operation":"search","query":"checkout","bundles":["book"]}}
```

或：

```json
{"final":{"answer":"依据已披露证据回答。[e0001]","citations":[{"evidence_id":"e0001","quote":null}]}}
```

新计划默认 `citation_mode=evidence-id-v1`。工具回复中的 `evidence_handles` 将短 ID 对应到已披露原文范围。模型只选择 ID，`quote=null` 表示引用整个范围；也可给出在该范围中唯一出现的精确引文，由宿主计算 UTF-8 字节位置。来源、内容哈希及索引代次均从宿主验证过的证据复制，不由模型生成。宿主把正文中的 `[e0001]` 转成对应引用序号，保存原始 `submitted_final` 与解析后的 `final`。未知 ID、重复选择、未选择的正文引用、歧义引文、篡改的原文以及正文手抄长哈希均被拒绝。

适配器必须读取请求的 `citation_mode` 和 `final_only`。需要旧格式的对照实验须显式配置 `citation_mode=raw-v1`，其引用仍需包含 `ref`、`content_sha256`、`generation`、`byte_start`、`byte_end` 和 `text`；精确子区间有效，实时读取的 generation 为 null。不同引用模式须新建冻结计划，不能直接覆盖旧结果。模型返回 action 后，由适配器包装成：

```json
{
  "action": {"final":{"answer":"...","citations":[]}},
  "usage": {"input_tokens":1000,"output_tokens":100,"cost":0.003}
}
```

适配器必须禁用模型的文件、数据库、网络、shell 和其他内置工具，只把请求中的消息发送给模型；不能自行读取评分文件或执行模型的工具指令。真实提供方响应中的用量、模型标识、价格表及成本计算依据建议附加到响应中，宿主原样保存 stdout。`cost` 必须与配置币种一致，涵盖本次全部账单项；若按价格表估算，应附上估算方式，不冒充账单实付。

适配器负责在调用前根据供应商的计费与 token 限制保证 `max_cost` 和 token 上限，包括隐藏推理 token、自动重试、工具费等；无法保证时应拒绝调用。宿主在启动适配器前预留单请求费用，回收已知余量；超时、缺失用量或适配器违约时保留未知费用预留并停止后续模型调用，不盲目重试。宿主只能约束可信适配器的调度，不能撤销供应商已经产生的账单。密钥从适配器的环境变量读取，禁止放入配置、命令行或日志。

## 执行与失败分类

```sh
python scripts/agent_evaluation.py run target/verification/agent-v2-001
```

每个任务、策略、重复轮次重新准备 CLI 项目及索引，独立对话，避免共享观察缓存。模型工具请求由宿主转换为 argv，禁止任意 shell、配置覆盖、修改命令和越权策略。项目配置隔离不是操作系统沙箱；访问隔离来自受限工具接口和受信任适配器。不能把通用本地 Agent 直接作为符合契约的适配器。

运行前重新校验计划、二进制、语料、宿主及可定位的适配器文件哈希。`runs` 目录采用排他创建，不允许对同一计划重复付费运行；中断后保留已有轨迹，另建计划，不能把缺失结果默认为成功。

记录区分 `preparation_failed`、`model_failed`、`tool_failed`、`answer_failed`、`empty_answer`、各类预算耗尽与未启动。可恢复的非法工具调用和 CLI 错误记录在 trace 中，消耗调用次数；CLI 的 partial（退出码 7）保留为覆盖信息。每次请求、模型原始响应、CLI argv、退出码、stdout/stderr、耗时、扫描预算、最终答案和用量均落盘。

### 预算与截止时间

预算从冻结的协议和配置读取，不是 CLI 或任意 Agent 的通用默认值。`limits.elapsed_seconds` 是每个场景从启动到最终回答的总时限，包括模型等待、生成、工具执行与多轮交互；每次调用只获得剩余时间。例如 300 秒或 600 秒表示整个场景的上限，不是每次模型调用的额度，也不等于 CLI 单次协作式 `--timeout-ms`（默认 30000 毫秒）。实际用量、超时和失败都保留在报告中。

每次模型请求的 `host_budget` 披露剩余时间、token、CLI 调用数和工具披露字节。策略由 `budget_policy` 冻结：

| 策略 | 预测的用途 |
| --- | --- |
| `functionality-first-v1`（默认） | 时间和 token 预测仅放入 `advisories`，不强制结束检索 |
| `evidence-first-v1` | 根据已观察到的 token/字节比例和有界时间预留提前收尾，用于历史对照 |
| `legacy-v1` | 保留旧版字节增长和耗时预测，用于复现旧实验 |

显式 CLI 次数或披露总量用尽、订阅账本只剩最后一次模型调用时，宿主可发出 `final_only=true` 请求。适配器此时只暴露最终回答；宿主独立拒绝继续调用工具，记录 `finalization_violation`。实际总时间、token、成本或全局调用额度已耗尽时直接停止，不保证还有最终回答机会。预测不是服务端硬限制，也不替代实际用量检查。

工具披露计入完整 CLI JSON、stderr 和证据 ID 元数据的 UTF-8 字节数；Skill 与系统提示不计入工具披露，但计入模型输入 token。超出剩余披露量的响应仅保存到审计轨迹，不发给模型、不加入证据，也不扣已披露量；允许在剩余调用与时间内调整后重试。该口径严于 v1 的“条目与原文”，不同口径不能直接比较。

`lexical-guided` 的正文额度为剩余披露量扣除同类调用已观测的封装及证据句柄开销，初始预留 1024 字节、正文最高 64 KiB。实际完整响应仍需核算，预留并非保证。订阅适配器的单请求输出 token 参数是提示，不单独作为硬限制；实际总 token 仍按调用后返回的用量检查。

CLI 的扫描、候选行、单页输出与索引容量限制见 [预算与分页](cli-contract.md#预算与分页)。宿主不自动扩大显式协议限制；分页不能补全未扫描的范围，容量或时间限制仍可能导致检索未完成。

### 检索提示与上下文

`retrieval_guidance=true` 是显式试验选项，默认 false。它提示模型逐项核对用户要求，区分相关主题与真正满足要求的证据。请求中的 `retrieval_progress` 只统计已披露的新候选和读取；连续两次搜索没有新引用时提醒调整元数据词、筛选或读取候选。它不访问评分答案、不判断语义任务完成，也不增加模型工具权限。该选项可能增加用量，应在相同任务与预算下单独评估；正确的部分回答和拒答仍然允许。

对 `metadata-explore`，一次搜索未带来新引用即可提示浏览已注册知识包目录；浏览发现新卡片后清除无进展状态。宿主不会替模型挑选答案文件，仍由模型依据披露的标题、类型和其他元数据决定读取对象。

`skill_context` 默认 `full`，发送全部 Skill Markdown；试验值 `entry` 只发送 `SKILL.md`，减少命令参考的重复输入。两种模式均保存完整 Skill 快照，具体发送内容保留在每次请求中。`entry` 不是按需加载，模型不能另外读取被省略的参考文件；宿主工具契约仍保持不变。新模式必须建立独立计划并验证任务覆盖，不能把少量定向任务的结果外推为全协议满分。

新报告分别汇总输入、输出、缓存输入 token 与模型调用次数。缓存输入是输入的子集，不能重复相加。`request_payload_bytes` 记录重复静态系统提示、历史和全部消息的 UTF-8 字节数；这些是消息大小观测，不是精确 token 归因，也不包含 Codex 自身隐藏提示。旧记录或缺失用量保持未知，不填零。该数据用于识别重放开销，不证明持续会话会得到同样的质量结果。

报告逐次结果及汇总保留 `usage_complete` 和 `known_tokens`；后者只表示已知小计。任一相关调用用量未知时，`tokens` 总量为 null，包含该运行的配对 token 差值也为 null，不通过排除未知运行生成更好看的比较。缺失结果同样不能假定为零成本、零用量。原始执行账本中的 `tokens` 仍是已观测累计值，须结合 `usage_complete` 解读。

已有离线索引且扫描预算紧时，可选择 `candidate-context`，它使用 CLI 已有的 `--candidate-budget`；仍须保留缺失索引、截断和缓存范围说明。`indexed-context` 继续作为独立的顺序扫描基线，不在宿主中静默切换策略。

## 策略工具与恢复

`lexical-guided` 允许词法搜索、索引读取和已发现目录的浏览；同步只在响应明确指出该知识包缺失索引后开放。`consecutive_empty_searches` 统计连续完整空查询，发现新候选后归零，缺失索引和不完整扫描不累计；它是进度信息，不是可用次数。重复查询校验保留大小写，因为 `refreshToken` 与 `refreshtoken` 的分词不同；同范围、同查询、同游标仅在相关知识包成功同步后允许重试。

宿主通过 `tool_capabilities.recovery` 提供空查询建议计数、已知目录、失败原因和结构化 `next` 动作。缺失索引建议显式同步；扫描不足建议浏览已知根目录后缩小范围，不能自动扩大显式预算；完整零匹配可继续改写或说明证据不足。索引搜索支持游标续页。宿主独立复核动作，Schema 隐藏不可用同步和未知目录。这里的执行规则只覆盖该宿主工具接口；直接调用 CLI 的其他 Agent 需自行接入。

恢复回归协议为 `fixtures/evaluation/agent-tasks-recovery.json`，覆盖自然问题、缺失索引、无答案及扫描不完整。比较完整 Skill 的旧策略与 `skill_context=entry` 的新策略时，应明确这是组合方案对照，不能单独归因于上下文缩减或执行约束。每任务三次重复仍是小样本，语义评分必须标明人工或助手复核，单独报告检索违规及 token 成本。

独立策略 `lexical-sync` 允许发现知识包、BM25 词法上下文检索、携带 generation 的索引读取，以及显式 `sync`。同步仅允许作用于隔离测试环境中已注册的知识包，由模型决定是否调用；宿主不会在缺失索引时自动修复。该策略不改变旧基线的工具权限，旧策略仍不能同步。缺失索引场景应在协议中设置 `sync: false`，并分别检查模型工具轨迹、最终答案及引用，不能仅把 `answered` 状态当作任务成功。它验证加载 Skill 且明确授权同步的受限 Agent，不证明任意 Agent 会自动发现 Skill。

宿主在每次请求的 `tool_capabilities` 中披露当前允许的操作和候选恢复条件。Codex 适配器据此生成 Schema：浏览策略不暴露搜索，元数据策略不暴露索引 generation，候选恢复仅接受已披露扫描上限对应的查询、知识包和过滤条件。宿主仍独立校验所有动作；旧适配器请求未提供此字段时保留原 Schema 兼容路径。

检索进度提醒区分元数据搜索、全文搜索和路径扫描上限。建议在已有证据足够、或没有具体且获准的下一步时收尾，明确回答已知部分和剩余范围；不强制把连续零结果视为不存在，也不以缺少新候选为由禁止继续查证。一次自检同样允许保留有依据的未知，不要求反复证明不存在。

新增泛化回归协议位于 `fixtures/evaluation/agent-tasks-generalization.json`，包含 52 份文档、改名路径、改写问题及不同恢复事实，使用原有 `--protocol` 参数执行。它是助手编写的新回归集，不是独立盲测留出集；结果须与原始任务和上下文配置分别报告。

## 评分与报告

```sh
python scripts/score_agent_evaluation.py worksheet target/verification/agent-v2-001 target/verification/agent-v2-001/grades.json
```

评分人检查最终答案、实际披露轨迹和 `prepared/grading.json`，填写：

- `reviewer`：评分人标识；`reviewer_kind`：human 或 assistant；`notes`：错误原因或边界说明。助手的初评必须标为 assistant，不能冒充人工审核。
- `required_claims[].grade`：correct / omitted / wrong，不能修改必要事实文字。
- `dimensions`：任务完成、审核信任、冲突保留、合理拒答，填写 pass / fail / not_applicable；任务完成不能不适用。
- `assertions`：逐条可验证断言，记录 text 和 supported 布尔值。非空答案必须有断言记录。
- `citation_supported`：逐个引用是否支持答案所关联的断言，与确定性字节校验分开。

```sh
python scripts/score_agent_evaluation.py report target/verification/agent-v2-001 target/verification/agent-v2-001/grades.json target/verification/agent-v2-001/report.json
```

评分器核对结果哈希、必要事实清单、引用出处及其已披露字节范围；没有完成评分的答案保持未知。空答案即使没有无依据断言也不能成功。任务成功要求必要事实完整、相关维度无失败、断言有依据、引用有效并覆盖要求的来源。合理拒答可在无答案任务中成功；在要求给出事实的任务中应分别记录合理性和未完成事实，不能混为任务成功。

报告保存逐次指标及分母、失败案例 ID、共同任务汇总和成对差异。`complete` 表示计划中各运行已有可判定的评分，并不表示全部任务成功，也不表示对一般任务有效；`human_review_complete` 独立表示人工复核是否完成。准备失败、工具失败等保留在结果里，不能通过删去失败运行美化完成率。

## 发布与离线验证

```sh
python scripts/agent_evaluation.py archive target/verification/agent-v2-001 target/verification/agent-v2-001.zip
python scripts/check_agent_evaluation.py target/release/okf
```

归档包含配置、任务、语料、Skill、运行轨迹、根目录中的评分/报告 JSON、复核脚本和 SHA-256 清单，不包含运行缓存。写出 ZIP 前核对冻结语料清单和内容哈希；语料缺失、增加或内容变化时拒绝生成归档。本地输出统一放在 `target/verification/`，使用后清理，不提交到 Git，也不保存在文档目录。需要发布评测结论时，将报告和归档作为 Release 附件或 CI artifact 提供，并注明入口与保留期限。打包命令不自动上传。

离线检查使用明确标注的模拟适配器和真实 CLI，验证策略限制、盲测输入、原文校验、预算扣减、拒绝重复运行、空答案评分及配对统计，默认交付脚本会运行。它不调用模型，也不产生模型质量结论。正式评测完成后，应根据失败案例决定后续改动；即使策略没有提升，只要实验有效，也应如实发布结果。

### 分片执行与旧批次引用审计

订阅配置通过 `execution_shards` 固定分片数，再分别执行 `run PLAN --shard 0` 等命令。各分片使用不重叠的任务、独立账本及静态分配的 token/调用额度，启动标记拒绝重复执行。全部结束后运行 `collect PLAN` 核对任务覆盖并合并账本。报告须记录并发数，因为它会影响耗时。

订阅模式可显式启用 `continue_after_timeout`：超时会话保留为失败，不重试；已知用量照常记录，无法取得的用量保持未知。后续会话可继续，但仍受调用次数上限约束。

早期宿主要求引用等于整个披露窗口，可能误拒绝准确的连续子区间。仅对这类旧批次，保留原始结果，执行 `python scripts/agent_citation_audit.py PLAN PLAN/citation-audit.json`，再为报告命令增加 `--citation-audit PLAN/citation-audit.json`，另存审计报告。原始口径报告必须保留，事后修正须明确披露；真实的字节偏移错误仍判无效。当前宿主已支持准确子区间，无需额外审计才能计分。
