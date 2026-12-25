# 窗格显隐与布局图标：设计评审

评审对象：[产品约定](pane-visibility.md)、[实现设计](pane-visibility-implementation.zh-CN.md)、[交互原型](pane-visibility-preview.html)。
以下是实现前对初稿的评审记录，保留当时的风险与建议供回归参考。当前交互以产品约定为准；这里的估算不是原生性能实测。

**结论：保留一棵逻辑树、显隐与活动正交、按状态画图的方案。暂不按现稿直接实现。**
常规的“隐藏 → 等待输入 → 恢复”链路成立。尚未保证每个后台会话都能无损找回、所有关闭入口的目标一致，
也未保证隐藏后助手的操作目标仍明确。性能的首要问题是状态更新的影响范围，而不是画 16×16 的图标。

## 一、实现前必须解决

### P0-1 可见数量不为零，不等于每个隐藏窗格都可恢复

[设计 §4–5](pane-visibility-implementation.zh-CN.md#L175) 同时要求保留最后一个可见叶，以及空间不足时拒绝恢复。
设一个叶的最小宽度为 `m`，分隔开销为 `g`。A、B 左右分屏，隐藏 B 后把窗口缩至 `m ≤ W < 2m + g`。
此时 B 等待授权：恢复 B 放不下，隐藏 A 被禁止。如果屏幕无法再放大，则用户只能破坏当前工作才能访问 B。

- **必须满足的新约束**：只要 B 单独放得下，就存在不关闭、不重建其他会话的办法访问 B。
  建议在同一 Tab 恢复菜单提供显式“单独显示 B”，必要时一次性收起其余可见叶、显示 B，提交前后都非空。
  不自动替换，不改原分屏比例，不把被收起的叶记作 RunningBatch。恢复全部仍可原子失败并说明原因。
- Tab 栏在 [Focus、全屏和部分单 Tab 配置](../../../src/cascadia/TerminalApp/TabManagement.cpp#L548) 中可能根本不可见。
  让已有 `togglePaneVisibility` / 命令面板能调用**同一份**恢复清单，无可见 Tab 锚点时锚定当前画布。无需新增子行 Restore。
- 不能假定原窗口一定能容纳完整树。反复“分屏 → 隐藏新叶 → 再分屏”能绕过画布的空间限制。
  在仅容得下两列的窗口中，`A|B` 隐藏 B 再分出 C，当前画布为 `A|C`，逻辑树为 `(A|C)|B`，回放时可能需要三列。
  [转移先回放 split](../../../src/cascadia/TerminalApp/TerminalPage.cpp#L17401)，[split 又先校验尺寸](../../../src/cascadia/TerminalApp/TerminalPage.cpp#L17798)，
  等回放结束才应用隐藏原因太晚。活体转移应在预检时带上目标可见集合，提交前校验版本，失败保持源端。冷启动不保存隐藏原因时，
  需在允许超出完整布局容量前定义无损回放策略；首版若做不到，先限制这类新增 split。树深与会话数也不能只受可见面积约束。

**验收**：小窗口、改变 DPI/字号、隐藏后新增分屏、移窗和 Keep Running 重接；每个存活 ID 都可恢复一次，不多启动一个进程。

### P0-2 “关闭其他”不能用一个 active ID 表示选中范围

对树 `((A|(B隐藏|C))|D)` 选中包含 A、B、C 的父组 G，执行 Close other panes。
[允许选中父组](../../../src/cascadia/TerminalApp/Pane.cpp#L444)，但[分支没有叶 ID](../../../src/cascadia/TerminalApp/Pane.cpp#L2685)。
[现有处理器](../../../src/cascadia/TerminalApp/AppActionHandlers.cpp#L217) 比较 `id != activePaneId`，此时每个叶都满足条件。
只加 `skipHidden` 仍会选中 A、C、D，不是预期的 D。反过来，对 G 直接 Close 又可能连带关闭看不见的 B。
[Tab 菜单](../../../src/cascadia/TerminalApp/Tab.cpp#L4040) 还会直接调用 [Tab::ClosePane](../../../src/cascadia/TerminalApp/Tab.cpp#L1384)，
并不经过新按钮计划复用的关闭检查。

- 先求操作范围：`CloseOther = 可见且允许关闭的普通叶 − 选中子树的叶`。明确单叶 Close 可以关闭点名的隐藏叶。
  有隐藏成员的组不能默默整组关闭；建议首版要求显式确认列出包含的隐藏数量，或禁止此组操作。整 Tab 仍按原策略。
- Sidebar、标题栏、中键、快捷键、Tab 菜单共享按内容身份解析的关闭计划。对话框后只允许缩小目标集，身份替换或范围扩大则放弃。
  原生退出和授权的协议操作保留各自策略，不强行弹用户对话框。对当前组、助手焦点和待关闭叶分别做测试。

### P0-3 焦点、当前输入叶和助手绑定不是同一个对象

从 A 打开辅助助手，助手保持焦点，此时从 Sidebar 隐藏 A，B 仍可见。
[助手返回键](../../../src/cascadia/TerminalApp/TerminalPage.cpp#L6063) 仍找原来源；[协议的隐式当前来源](../../../src/cascadia/TerminalApp/TerminalPage.Protocol.cpp#L78)
也可取到 A。另一个入口是父组选中后，[GetLastFocusedTerminalControl/Content](../../../src/cascadia/TerminalApp/Pane.cpp#L1199)
沿旧 `_parentChildPath` 或第一孩子返回控件，不检查隐藏状态；仅修方向导航和广播不够。

- 区分 `selection`（组或叶）、`visibleInputLeaf`（人类输入及返回焦点）、`boundSession`（已绑定请求）。
  隐藏或移除叶后修复旧路径；隐式 SendInput、粘贴、搜索、F6 和助手返回只选有效可见叶，无目标就明确失败。
- 已有请求按原会话处理，不把 A 的命令自动改投 B。新“当前 Shell”请求在来源隐藏且目标不明确时应提示重新选择，
  或显示明确的隐藏目标及现有确认。对明确 ID 的合法会话读写不扩大或缩减权限。

## 二、状态与交互一致性

| 优先级 | 可复现的风险 | 建议与验收 |
| --- | --- | --- |
| P1 | 打开菜单时 Working，点击前 Core 已收到 Blocked，但 [200 ms 尾部通知](../../../src/cascadia/TerminalControl/ControlCore.cpp#L410) 尚未送达。重新读 UI 缓存并不等于重判。 | 点击时从当前所有者校验连接、活动版本和已接纳的状态，变化或不确定者跳过。对提交后才到达的请求只提示，不自动恢复。不要在解析器锁下调用 UI，也不等待 WTA 往返。 |
| P1 | `Working + Blocked` 的最终类别为 Blocked，但[子行仍可能按 workingPanes 画转圈](../../../src/cascadia/TerminalApp/TerminalPage.cpp#L17098)。关闭状态文字后，等待可能看成仍在运行。 | 小图、子行、标题和批量选择统一使用有效类别；实时 `needsAttention` 与历史 `unread` 分开。纯 OSC 请求即使没有未读结果也要可见。分别覆盖 OSC 7501、有效 9;4、Clear 后新进度、Hook 请求和断线。 |
| P1 | [子行未读归属](../../../src/cascadia/TerminalApp/TerminalPage.cpp#L17136) 用行的 `Pane::ContentId()` 比 `control.ContentId()`。两者来自独立计数器；[分屏还会新建叶后覆写 ID](../../../src/cascadia/TerminalApp/Pane.cpp#L2644)。[Header](../../../src/cascadia/TerminalApp/TabHeaderControl.cpp#L277) 又仅按子行区是否展开抑制未读点，未使用“提醒是否实际落在行上”。 | 统一比较 Pane ID。只有全部提醒都有对应可见行时才能抑制 Tab 兜底。测第三次分屏、移窗、筛选掉提醒行、辅助助手单独提醒。Agents only 的[父标签和子行匹配](../../../src/cascadia/TerminalApp/TabManagement.cpp#L2720)还要统一，避免仅靠 CLI 标题识别时切换活动叶导致整个标签消失。 |
| P1 | [焦点回调](../../../src/cascadia/TerminalApp/TerminalPage.cpp#L14275) 会确认结果，布局重挂或 MRU 兜底可能把未读标成已读。[文档](../../program-status.md#L70)与[显式聚焦 E2E](../../../test/e2e/tests/Feature.ProgramStatus.Tests.ps1#L146)要求焦点不等于确认，但[关闭标签后的自动聚焦测试](../../../src/cascadia/LocalTests_TerminalApp/TabTests.cpp#L13898)有不同预期。 | 单独定义用户输入、显式导航和布局修复。至少保证预览、菜单、显隐导致的临时焦点不确认结果；同时检查 `ProgramStatusChanged` 和 `Focused` 两条路径。不要用一次全局布尔开关吞掉后续真实输入。 |
| P1 | [桌面通知点击](../../../src/cascadia/TerminalApp/TabManagement.cpp#L3259) 直接聚焦隐藏叶会失败；[任意叶关闭](../../../src/cascadia/TerminalApp/Tab.cpp#L2027)会退出 zoom。 | 通知找回所属 Tab 后，提示或定位到同一恢复菜单。后台隐藏叶自然退出时，若 zoom 目标仍在，保持 zoom、草稿和焦点。 |
| P2 | 16×14 像素下四个上下分屏已经放不下四个 3px 格和三个 1px 间隔。1px 不能可靠同时表达状态、斜纹和焦点。 | 密集时优先保留需要介入的标记、隐藏数量和可读清单。放大图单独计算，超长列表要有可用键盘访问的详情视图，不能只靠会消失的 Tooltip。 |

## 三、性能：真正需要改变的路径

以下是基线源码的成本分析，不是新增功能的实测耗时。`T` 为窗口标签数，`N` 为当前页全部运行时终端数，`P` 为目标 Tab 叶数。

1. [ProgramStatusChanged](../../../src/cascadia/TerminalApp/TerminalPage.cpp#L15214) 经过[遍历定位所有者](../../../src/cascadia/TerminalApp/TerminalPage.cpp#L15013)，
   调用 `_UpdateProgramStatusForTab`、`_UpdateAgentCompletions`、`_ApplyTabListProjection`。其中[未读刷新](../../../src/cascadia/TerminalApp/TerminalPage.cpp#L14179)
   会遍历运行时标签，再对每个已拥有且已连接的控件读取状态。假设 128 个符合条件的控件、合并后每秒共 40 次该事件，
   仅此分支就要求 `128 × 40 = 5,120` 次状态读取/秒。这是按调用链推算的工作量，不是测得的吞吐率。
2. [ProgramStatusJson](../../../src/cascadia/TerminalControl/ControlCore.cpp#L658) 在锁内取得快照并选代表任务，锁外构造 records/results、
   字符串化，随后 [TerminalPage 再解析](../../../src/cascadia/TerminalApp/TerminalPage.cpp#L13213)。[Store::GetSnapshot](../../../src/terminal/adapter/ProgramStatus.cpp#L209)
   还要复制、查找继承字段和排序。该 JSON getter 也推进代表任务及用户输入确认的版本水位，替换时不能忽略副作用。
3. [标签列表投影](../../../src/cascadia/TerminalApp/TabManagement.cpp#L2461) 即使传入单个 changedTab 仍重建 owners、逐个调用
   [线性 StateFor/MoveTarget](../../../src/cascadia/TerminalApp/TabListViewModel.h#L119)，存在 `O(T²)` 部分。
   [每行从根定位叶](../../../src/cascadia/TerminalApp/TerminalPage.cpp#L17013)、[任务栏逐个查找覆盖项](../../../src/cascadia/TerminalApp/Tab.cpp#L1669)
   也有 `O(P²)` 路径。只在绘图末尾做去重无法消除这些成本。
4. `Hide` 不等于停绘。移除 XAML 宿主不能证明 Atlas 停止绘制；[Detach](../../../src/cascadia/TerminalControl/ControlCore.cpp#L481)
   又会撤销状态通知，[WindowVisibilityChanged](../../../src/cascadia/TerminalControl/ControlCore.cpp#L3488) 传给 ConPTY，均不等价于停止视图绘制。
   普通终端的 [DEC 2026 同步输出超时](../../../src/renderer/base/renderer.cpp#L550) 依赖绘制路径。若要抑制隐藏帧，先保证协议计时、
   查询、输出排空和 UIA 正常；恢复必须在无新输出时也能画出最新一帧。
5. [尺寸更新](../../../src/cascadia/TerminalControl/ControlCore.cpp#L1818) 可能清选择、通知连接并触发[主缓冲区重排](../../../src/cascadia/TerminalCore/Terminal.cpp#L401)。
   一次 `PaneProjectionChanged` 不代表只有一次真实 Resize。批量先计算最终布局再挂载，禁止逐叶动画、瞬时 0 尺寸及中间 `UpdateLayout()`。

### 建议的成本边界

| 变化 | 建议路径 | 目标成本（不含 VT 解析和必要 I/O） |
| --- | --- | --- |
| 单个活动变化 | 所有者索引按控件 ID 和连接代次校验；每叶保存轻量摘要，按新旧值增减 Tab 计数。脏集合在窗口级合并，只更新受影响的投影。 | 已有定长摘要后的路由和计数平均 `O(1)`；绘制按变更格子或固定像素预算。不能复制整棵树或重建全窗口。 |
| 仅百分比或描述变化 | 只刷新实际展示该值的子行、元数据、任务栏和已打开的详情。活动搜索若依赖该字段才重判该标签。 | 小图样式没变时零重绘，零几何重算。协议和事件回执不能因绘图合并丢失。 |
| 分屏、关闭、比例变化 | 布局与活动版本独立。一次后序缓存最小尺寸，再一次前序分配矩形；拖动每帧最多一次，结束补最终值。 | 全量 `O(P)`，局部按受影响子树。避免在各层调用递归 `minimum`。 |
| 批量显隐 | 读取目标 Tab 的最新摘要，一次规划、一次提交。 | 最坏 `O(P)` 的规划合理；另计实际受影响的终端重排。单独隐藏不可能保证整体常数时间。 |
| 详情与冷路径 | 复用已有协议所需的快照，图标不再取全量 JSON。详情按需生成，未实例化视图保留模型而不建 XAML，销毁时释放索引。 | 展示完整清单至少要处理 `P` 项；不应把该成本放在每次状态变化上。 |

不要预先认定 `Path` 或 `WriteableBitmap` 必胜。先实现固定尺寸、复用元素、无每格时钟的版本；只有绘图成为热点时才对照测量。

## 四、证据和放行条件

- 用 Node 从原型提取实际的 `running`、`dispatch`、`repairFocus`、`visible`、`remove`，屏蔽 DOM 渲染。
  1–4 叶、每叶 6 种活动 × 3 种显隐原因、逐一选择可见活动叶，其余按固定 MRU 顺序，共 146,022 个有效初始状态。
  批量隐藏、重复幂等、仅恢复批量与恢复全部通过；另检查 101,808 次普通隐藏再恢复、577,800 次单叶删除回退。
  不覆盖父组选中、XAML、尺寸、转移、助手、异步时序或原生性能。
- 对[原型绘图](pane-visibility-preview.html#L286)插桩：64 叶偏斜树的 `minimum()` 被调用 4,032 次，后序一次只需访问 127 个树节点。
  注入五个上下分屏时，示例版得到 `3,3,3,3,-2` 的高度。该原型明确只覆盖样例，不能原样移植；正式版必须测试密集降级和非负矩形。
- 原生放行前使用同一机器、同配置 Release 做基线/候选 A/B：1、8、32 个 Tab × 4 叶；另测单 Tab 16 叶、深链、长滚动缓冲、
  75% 隐藏、持续 TUI 输出、0/1/256 条任务记录、纯状态变化及混合 Blocked。覆盖横向 Compact、展开 Sidebar、筛选及未显示的窗口。
- **硬指标**：单叶活动不因预览读取无关叶的 JSON；纯状态不重排画布；百分比不变色时不重画地图；每批每个尺寸变化的终端最多一次有效 Resize；
  空闲时预览无周期唤醒；100 轮显隐/切布局后未遗留额外控件、订阅或助手进程。
- **实测指标**：分别记录“解析到通知”和“通知到可见更新”的 p50/p95/p99、UI 线程时间、前台输入延迟、分配、私有内存、隐藏终端的
  Paint/Present 与 GPU 占用。固定一个脏叶增加空闲 Tab 时，新增预览成本不应随 `T` 增长。未获得这些数据前，不声称达到理论最优。
