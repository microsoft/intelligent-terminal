# 窗格显隐与横向标签布局预览：实现设计

[产品约定](pane-visibility.md) · [交互原型](pane-visibility-preview.html) · [预览图](pane-visibility-preview.png)

[设计评审](pane-visibility-review.zh-CN.md)记录了实现前的边界条件和性能目标。下文的类型示意用于说明职责；原生实现以源码为准。

- [PanePresentation.h](../../../src/cascadia/TerminalApp/PanePresentation.h)：状态归一、批量计划和密集布局矩形分配。
- [Tab.Panes.cpp](../../../src/cascadia/TerminalApp/Tab.Panes.cpp) / [Pane.Visibility.cpp](../../../src/cascadia/TerminalApp/Pane.Visibility.cpp)：按内容 ID 操作、焦点回退、布局和转移。
- [Tab.PaneChrome.cpp](../../../src/cascadia/TerminalApp/Tab.PaneChrome.cpp)：窗格标题、原生布局图标及悬停预览。
- [Feature.PaneVisibility.Tests.ps1](../../../test/e2e/tests/Feature.PaneVisibility.Tests.ps1)：私有包下真实 PowerShell、OSC、UIA 和会话保持验证。

原型可直接用浏览器打开。右侧的放大图、状态选择器、比例滑杆仅用于验证设计，不在产品里增加常驻面板。

**只有画布按显隐重新排版。** 横向标签的图标、悬停预览、侧边栏和恢复菜单都从完整的逻辑分屏树读取数据。
隐藏是用户对布局的选择，运行状态是程序报告的事实。两者可以同时成立，不能用一个枚举互相覆盖。

![同一个标签：B 隐藏且等待输入，C 可见且正在运行，D 隐藏且已完成](pane-visibility-preview.png)

## 1. 用同一组窗格验收两个布局

图中左右是同一个标签的两种展示方式。A–D 是示例代号，不用标题或字母路由操作。

```text
完整分屏树（也是图标）        隐藏 B、D 后的画布        只恢复 B 后的画布
┌───────┬───────┐           ┌───────┬───────┐        ┌───────┬───────┐
│       │   B   │           │       │       │        │       │   B   │
│   A   ├───┬───┤           │   A   │   C   │        │   A   ├───────┤
│       │ C │ D │           │       │       │        │       │   C   │
└───────┴───┴───┘           └───────┴───────┘        └───────┴───────┘
```

1. A 是当前 Shell，B、C 正在工作，D 已由用户手动隐藏。在标签上右键执行“隐藏运行中的窗格 (2)”。
   画布只剩 A。图标仍有四格，B、C、D 有斜纹；展开的侧边栏仍有四行。
2. B 请求授权、D 完成。B 原位变黄，D 原位变蓝，二者都保留斜纹和“已隐藏”标记。
   不切换标签、不弹出窗格、不打断 A 中的输入。
3. 在标签菜单单独恢复 C，得到图中状态。再单击侧边栏 B 的“已隐藏”标记，B 恢复并获得焦点，D 仍隐藏。
4. 重置后重复第 1、2 步，选择“仅恢复批量隐藏的窗格”。B、C 都恢复，哪怕 B 已经不再运行。D 不恢复。

## 2. 数据所有权与身份

### 2.1 不建立第二棵可变分屏树

[Pane.h](../../../src/cascadia/TerminalApp/Pane.h) 中的左右子树、`_splitState` 和 `_desiredSplitPosition`
仍是布局的唯一来源。让普通叶节点随内容保存隐藏原因，移除 [Tab.h](../../../src/cascadia/TerminalApp/Tab.h)
里只能记录一个目标的 `_hiddenPane`。内部节点缓存子树计数，不再独立保存用户显隐意图。

```cpp
// 建议的 TerminalApp 内部值类型；不增加对外协议或 settings.json 字段。
enum class HideReason { None, Manual, RunningBatch };
struct PaneCounts {
    uint32_t ordinary;       // 普通叶总数，包括隐藏项
    uint32_t shown;          // 未被用户隐藏的普通叶数，不受 zoom 影响
    bool hasCanvasContent;   // XAML 是否需要这一支，包含未 stash 的辅助助手
};
```

- 普通叶：有内容和 `Pane::ContentId()` 的非助手叶，含 PowerShell、直接运行的 Agent CLI 和已有的非终端分屏。
  非终端叶没有运行状态，不批量隐藏。独立 Settings 等非终端标签保留原有图标和菜单。
- 辅助助手：`AgentPaneContent` / `IsAgentPane()`，不是“正在运行 Agent 的普通终端”。沿用
  `StashAgentPane`、`RestoreStashedAgentPane`、预热和助手栏，不计入普通叶，不分配图标格子或侧边栏子行。
  “恢复全部”不唤醒它。它的通知和任务栏贡献保持原有路径。
- `IsHidden()` 和 `WalkTree(skipHidden=true)` 的快速判断由投影计算：普通叶看 `reason != None`，
  辅助助手看原有 stash 状态，内部节点看 `!hasCanvasContent`。旧 `_hidden` 若保留只能作缓存，不能再作为另一份普通叶意图。
  旧的组隐藏入口一次标记该组的普通叶；允许只恢复其中一叶，不给祖先留下另一层遮罩。
- 同一内容在 `_Split`、`_takePaneContent`、`_setPaneContent`、`_CloseChild` 中迁移时，连同原因一起移交，
  清空旧节点。提升剩余子树时复制其方向和 `_desiredSplitPosition`，不要继承已消失父分隔条的比例。
  新分屏默认可见。`GetLeafPaneCount()` 继续表示真实叶数，不能改为画布计数。

### 2.2 不混用四种身份

| 身份 | 用途 |
| --- | --- |
| 所属窗口的 `TerminalPage`、Tab 弱引用及 `Tab::StableId()` | 解析右键目标；标签换序、后台标签和对话框等待都不能改为当前选中标签。 |
| `Pane::ContentId()`（32 位） | 当前树内的操作、子行复用、布局格子和 `FindPaneByContentId`。分屏/合并时跟内容走。 |
| `TermControl.ContentId()`（64 位） | `ContentManager` 的内容、进度仲裁和进程内活体转移。不能截断后假定等于 `Pane::ContentId()`。 |
| 连接 `SessionId()`、已有 generation/epoch/revision | 校验 OSC、Hook、异步回调与重连。重启连接可能复用控件和内容 ID，不能继承旧连接状态。 |

`Pane::Id()` 只在当前 Tab 内用于现有焦点和 MRU 导航，转移后可重编号。标题、行下标、几何位置、Agent 名都不是键。
对话框后重新解析所属 Tab 和目标；若已关闭、移走、换了连接或关闭范围扩大，放弃旧请求，不把操作转发给同名窗格。

### 2.3 一份只读快照，多个消费者

给 `Tab` 增加 `GetPaneLayoutSnapshot()`。在 UI 线程遍历一次，不跳过隐藏分支。保留原 `GetVisiblePaneSnapshot()`
的可见性契约供可见目标调用者使用，不要全局去掉其过滤条件。

```text
TabPaneSnapshot
  tabId, layoutRevision, visibilityRevision, activityRevision
  nodes[]  = Split(axis, firstFraction, firstIndex, secondIndex) | Leaf(leafIndex)
  leaves[] = paneContentId, connectionId?, title, iconIdentity, kind,
             ordinal, hideReason, active, effectiveActivity, progress?, unread, needsAttention
```

`nodes` 是按值导出的逻辑布局，去掉辅助助手并提升其唯一普通子树。`leaves` 按第一子树、第二子树的顺序编号。
状态由 `TerminalPage` 按精确的控件绑定补齐。快照不持有 `Pane`、`TermControl`、XAML 元素或终端文本缓冲区。
按 `paneContentId` 建索引，避免每个格子再查整棵树。几何、显隐、状态可分别更新，发布给 UI 时使用同一版本。

| 消费者 | 集合 |
| --- | --- |
| 画布、方向导航、分屏目标 | 未隐藏的叶；画布额外遵守 zoom 和助手布局。 |
| Sidebar | 所有普通叶，然后应用用户已选的搜索、Agents only、分组展开规则。隐藏本身不是过滤项。 |
| 横向小图、放大图和清单 | 所有普通叶，忽略画布压缩、zoom、Sidebar 过滤及是否选中。 |
| 恢复菜单 | 该 Tab 所有 `reason != None` 的普通叶，不受 Sidebar 筛选影响。 |
| 会话跟踪、输出、标题、进度、退出、整 Tab 关闭 | 真实的完整树，含隐藏项；不改现有助手的生命周期。 |

## 3. Running 的唯一判定

在 [TerminalPage.cpp](../../../src/cascadia/TerminalApp/TerminalPage.cpp) 抽出每个控件的 `ResolvePaneActivity`。
让图标、子行、标题栏、恢复清单和批量命令共享其**类型化结果**。正文是否显示 Status 字段只影响文本呈现。

1. 先验证所有权和连接。正在转移、未连接、已关闭或失败的连接不可批量隐藏。保留的退出输出标记为已退出，
   保留真实的错误或未读结果；`Done` 不等于连接退出。
2. 复用 `_ReadProgramStatus` → `_ProgramPaneStatus`，把 [OSC 7501](../../program-status.md) 和已接纳的
   Hook/ACP 事实交给 [ProgramStatusPresentation::Reduce](../../../src/cascadia/TerminalApp/ProgramStatusPresentation.h)，
   **每次只传一个 PaneStatus**。沿用优先级：输入请求 → 连接或规范状态失败 → 阻塞 → 需关注 → 工作中 →
   任务错误 → 完成 → 空闲 → 未报告。阻塞和工作可并存；不能用 `workingPanes > 0` 或是否有转圈判断。
3. 没有有效的程序状态覆盖时，保留 `_RichTabAgentInfoForControl` 给出的有效当前活动及
   [已有 OSC 9;4 仲裁](../hybrid-agent-session-tracking.md)。只接受当前连接、当前所有者允许呈现的旧式进度。
   遵守 `nativeLeaseActive`、`SuppressesLegacyBadge()`、规范状态优先级和进度回执；不能把旧的 Working 重新 OR 回来。
   `SuppressesNativeAgentLegacyPercent` 影响百分比，不等价于消除活动。没有该功能开关或没有 WTA 时，仍可使用有效的其他来源。
4. 旧式 `1/3` 为工作中（包括真实的 0%），`2` 为错误，`4` 为暂停，`0` 清除旧式进度。OSC 133 A、Root Clear、
   重连后不复活已作废的进度。仅有启动元数据、标题、会话仍存活、文件更新或 UI 文案不构成运行标记。
5. 未读和需处理是附加信息。复用 `_HasUnreadAgentActivity` 的规则，另保留阻塞/输入请求的实时提醒。
   例如 Working 加旧的未读错误仍按 Working 处理，旧结果不能丢。读取图标或打开菜单不调用任何 acknowledge 方法。

| 输入示例 | 结果 | 批量隐藏候选 |
| --- | --- | --- |
| 普通 CLI 只报 OSC 7501 Working，无 WTA | Working | 是 |
| 同一窗格父任务 Working，子任务请求权限 | Blocked | 否 |
| Hook 请求输入，稍后又收到进度 | InputRequest | 否 |
| 规范 Working，程序报 Done | Working，保留完成信息 | 是 |
| 有效的 OSC 9;4 状态 3，无百分比 | Working | 是 |
| 旧式转圈已失效，当前是 Idle、Paused、Error 或未知 | 使用当前状态 | 否 |
| 菜单打开时 Working，点击前变为等待输入 | 以点击时状态为准 | 否 |

## 4. 从按钮到操作

### 4.1 目标明确的公共入口

- [TabStrip.idl](../../../src/cascadia/TerminalApp/TabStrip.idl) 末尾追加 `PaneHideRequested`，复用
  `TabStripPaneEventArgs(TabViewItem, ContentId)`。已有 `PaneCloseRequested` 和中键关闭走同一条路径。
- 标题栏通过所属 Tab 的弱引用和 `ContentId` 处理聚焦、拖动、`Hide` 和 `Close`。跨 Tab 移动时销毁旧标题栏，
  在目标 Tab 重新绑定。操作前用 `Tab::FindOrdinaryPane` 验证当前内容归属，不捕获旧 `Pane*` 或下标。
- 将 [TabManagement.cpp](../../../src/cascadia/TerminalApp/TabManagement.cpp) 的 `_ClosePaneFromTabStrip`
  中按目标关闭的部分提取为 `_ClosePaneByContentId`，保留去重、`GetPaneCloseScope`、只读及 `ConfirmOnClose` 检查、
  异步后重查和 `_HandleClosePaneRequested`。不能先聚焦再调用 `_CloseFocusedPane`，不能绕过 WTA 关闭通知。
- 显隐操作由 `Tab::ApplyPaneVisibility` 一次提交；不调用 `Close()`、`Shutdown()`、`DetachPane()`、历史恢复或进程启动。
  Hide 不进入最近关闭记录。Close 仍是破坏性操作，即使 Tab 开启了 Keep Running。

### 4.2 标签右键菜单

在 [Tab.cpp](../../../src/cascadia/TerminalApp/Tab.cpp) 的 `_CreateContextMenu` 中靠近 Split，独立于 Close 分组。
横向、竖向和折叠栏使用同一份 Tab 菜单。支持 Shift+F10 / 菜单键；不新增默认快捷键。

```text
隐藏运行中的窗格 (N)
恢复隐藏的窗格 (M)  ›  2 · Claude Code · 等待输入
                      4 · Copilot · 已完成
                      ─────────────────────
                      单独显示此窗格 › 2 · Claude Code
                      仅恢复批量隐藏的窗格 (K)
                      恢复全部 (M)
```

在 `TerminalPage::_InitializeTab` 参照 `SetHeaderResolver` 注册只捕获弱引用的菜单数据回调和操作处理器。
`Tab` 不直接查询 WTA 或访问其他窗口。`Opening` 与点击时都在 UI 线程解析被右键点击的 Tab，
由 Page 提供最新状态，Tab 生成操作计划。命令不能读取 `_GetFocusedTabImpl()` 替代原目标。
N 是实际可隐藏数而非 Working 总数，M 是所有隐藏数，K 是批量隐藏数。0 项禁用；非分屏标签不显示无关命令。
重复标题加位置编号，过长标题截断，状态和编号优先。点击时重新求值；列表项已过期则无操作。
`_IsCollapsedContextMenuItemAllowed` 要允许容器及子项。动态子项重建时从 `_contextMenuItemStates` 清理旧引用，
不能每次 Opening 都留下旧回调。触发后台标签菜单不能修改当前窗口的选中项或把焦点移到后台。

```text
planHideRunning(tab):
    shown = 当前所有 reason == None 的普通叶（包括被 zoom 暂时遮住的同级）
    targets = shown 中拥有有效连接且 effectiveActivity == Working 的终端叶
    if targets 非空且 targets 数 == shown 数:
        从 targets 去掉一个：当前普通叶 → 最近使用的可见普通叶 → 树序第一项
    return targets
```

| 操作 | 变更 | 焦点 |
| --- | --- | --- |
| 单独 Hide | 可见普通叶数大于 1 才设 `Manual`，不要求 Running。 | 非活动目标不抢焦点；活动目标消失时选剩余可见 MRU。 |
| Hide running | 一次标记计划中的叶为 `RunningBatch`，不改变已隐藏叶的原因。 | 先确定最终集合，再选一次焦点。 |
| 恢复单个 | 只清该 ID 的原因。 | 目标为该 Tab 的活动叶；仅已选中的 Tab 获得实际输入焦点。 |
| 单独显示 | 在同一事务内恢复点名的隐藏叶，其他可见普通叶设为 `Manual`，已经隐藏的兄弟保持原原因。 | 对应 Tab 的活动叶变为目标。 |
| 仅恢复批量隐藏 | 清所有 `RunningBatch`，包括前几次操作留下的项。 | 保持原活动叶。 |
| 恢复全部 | 清所有普通叶原因，不处理助手。 | 保持原活动叶。 |
| 关闭、自动退出或移走最后一个可见叶 | 若仍有隐藏普通叶，恢复最近使用的幸存者，否则沿用正常最后叶关闭逻辑。 | MRU 不可用时按树序。整 Tab 关闭不做中途恢复。 |

这是一次性命令，不订阅“变为 Working 就隐藏”。隐藏后变为 Done、Blocked、Error 只更新提示，不自动恢复。
旧 `togglePaneVisibility` 在无隐藏时隐藏选中叶/普通组，若这样会隐藏所有可见普通叶则不执行。只有一个隐藏叶时恢复它；
多个独立目标时打开所属 Tab 的恢复清单，不猜一个目标。已有助手快捷键仍专门控制助手。
**不在子行、标题栏、预览图或通知里新增 Restore 按钮。**

## 5. 画布、焦点和输入

### 5.1 让一整支可以为空

[Pane.cpp](../../../src/cascadia/TerminalApp/Pane.cpp) 当前 `HidePane` 假定兄弟可见，`RestorePane` 会把两个兄弟
一起挂回去。不能循环调用它们实现多隐藏。用统一的 `ReconcileVisibleLayout` 处理普通显隐和结构变化：

1. 确认目标仍属于该 Tab。空计划直接返回，不退出 zoom。预计算可见子树、焦点和最小尺寸，合并一次操作中的事件。
2. 若必须改动已 zoom 的树，先在其所属 Tab 退出 zoom；不要清空另一个已选 Tab 的 `_tabContent`。
3. 自底向上计算 `PaneCounts`，自顶向下仅更新受影响分支的边框、Grid 行列和分隔条。保留 `_firstChild`、
   `_secondChild`、方向、比例以及隐藏叶的内容与事件。只从画布移除隐藏支的 XAML 宿主，不清空终端内容。
4. 最终修复活动叶、MRU、助手目标指示、连接图标和可见焦点。一次性发布 `PaneProjectionChanged`；不要逐叶刷新整个 Sidebar。

| 有画布内容的子树数 | XAML 与尺寸 |
| --- | --- |
| 0 | 这支不占空间，也没有分隔条、边框命中区或键盘焦点。 |
| 1 | 唯一子树放在第 0 行/列，占满父区，继承外边框。去掉分隔条，释放旧指针捕获并还原光标。 |
| 2 | 按原方向和比例布置两支，重新安装一条分隔条；不能重复挂载同一个 UIElement。 |

`_CreateRowColDefinitions`、`_ApplySplitDefinitions`、`_PositionSplitter`、`Restore`（退出 zoom）、`_CloseChild`、
交换窗格和旋转分屏都要遵守同一规则。隐藏相关关闭不跑依赖双轨道的动画。只调节两侧都可见的分隔条。
方向导航、`_GetOffsetsForPane`、`PreCalculateCanSplit`、`_GetMinSize`、`_CreateMinSizeTree` 和 snapped-size
递归采用压缩后的布局；单支将整个尺寸传给唯一可见孩子。不要改变保存的偏好比例来表达显隐。

窗口缩小后恢复时按最小尺寸临时限幅；若目标集合根本放不下，保留原布局、告知用户放大窗口后重试，不做半次批量恢复。
最后可见叶离开时的兜底优先保留可用画布。隐藏的控件保持上次有效行列，不能给 ConPTY 发送 0×0 或伪造窗口最小化。
首次启动和活体转移须先完成有效尺寸初始化；恢复时使用新布局和 DPI 重新测量，不能重启进程或重放输出。

### 5.2 隔离误输入和误关闭

- `PreparePaneFocus`、`FocusPane`、`_FocusFirstChild`、前后顺序、父子导航、F6、鼠标跟随和 Sidebar 回退都排除隐藏支。
  `_ActivatePaneFromTabStrip` 在退出 zoom、选择标签和直接调用 `content.Focus()` **之前**校验目标。
- 保留焦点仍有效的终端、搜索框或重命名框。XAML 重新挂载后如需延迟 Focus，参考助手 stash 的低优先级派发，
  再次验证选中 Tab、活动 ID、可见性、XamlRoot 和用户是否已移走焦点。后台 Tab 只改逻辑活动叶。
- `BroadcastKey/Char/String` 用 `WalkTree(..., true)` 跳过隐藏支，发送端也检查归属与可见性；恢复后遵循当前广播开关。
  [AppActionHandlers.cpp](../../../src/cascadia/TerminalApp/AppActionHandlers.cpp) 的 `_HandleCloseOtherPanes`
  不收集隐藏叶，异步确认后逐个重查。整 Tab 关闭仍包含隐藏叶，并遵循原有关闭确认和 [Keep Running](../tab-keep-running.md)。
- [TerminalPage.Protocol.cpp](../../../src/cascadia/TerminalApp/TerminalPage.Protocol.cpp) 中已有显式 `focus_pane`
  只能恢复所指会话，不能再用无参 `ShowPane()`。指定隐藏目标的 `SplitProtocolPane` 若无法聚焦则返回失败，禁止落在其他叶。
  不改变已授权按会话读写、MCP 确认或通知归属。预览、隐藏、侧边栏刷新都不产生输入或代用户确认。

## 6. Pane 标题栏和 Sidebar

### 6.1 XAML 标题栏

在 `TerminalPage.xaml` 定义 `PaneHeaderTemplate`，由 Tab 在有分屏时按需实例化。标题栏是原叶 Grid 的子元素，
通过内容边框的上边距预留位置，不重新挂载 `IPaneContent::GetRoot()`，不改助手的 `AgentPaneContent.xaml`。

- `ordinary >= 2` 时每个可见普通叶有标题栏，包括隐藏后唯一留在画布的叶。真正单叶不分配标题栏。
- 目标高度 32 DIP，标题 `*` 单行省略，状态、隐藏和关闭列 `Auto`，按钮命中区至少 24×24 DIP。
  窄窗格先收起状态文案，再截断标题，保留按钮。标题栏高度进入首次分屏的可行性检查、最小尺寸和行数计算。
- 标题跟随该叶的内容标题，不用当前 Tab 的重命名覆盖所有叶。点击标题聚焦本叶；两个按钮各自消费事件，
  不冒泡给 `_borderTappedHandler`。焦点订阅仍挂真实内容根，不把按钮获得焦点解释成向终端输入。
- 在分拆、合并、关闭和转移时先从旧宿主释放内容再挂新宿主，撤销旧标题栏事件。标题更新不重建 TermControl。

### 6.2 隐藏行一直在，身份和状态分开画

[TabStrip.xaml](../../../src/cascadia/TerminalApp/TabStrip.xaml) 的 `TabPaneItems` 中建议如下：

```text
⌄ 开发工作区                          2 已隐藏
  ◉  PowerShell                       隐藏  ×
     空闲
  ◉  Claude Code   [眼睛划线 已隐藏]          ×
     等待输入 · 需要授权
  ◉  Codex                            隐藏  ×
     工作中 · 60%
  ◉  Copilot       [眼睛划线 已隐藏]          ×
     已完成
```

- `_RefreshTabStripPaneItemsCore` 不再只枚举 `GetVisiblePaneSnapshot()`。`IsGroup = ordinary > 1`，即使只剩一个可见叶。
  `_IsPaneRowProjectionEligible` 只做现有类型、筛选判断，不能因 `IsHidden` 把行移除。标题、目录、进度和未读仍更新。
- 在 `TabStripPaneItem` 的 IDL 末尾追加 `IsHidden`、`CanHide` 和需要的可观察显示属性。`TabStrip::SetPaneItems`
  按 `ContentId` 原地同步，保持顺序、展开状态、滚动和键盘焦点。隐藏行 `IsActive=false`，不得套用助手来源的活动高亮。
- 标题旁单独预留 `Auto` 列显示眼睛划线和本地化“已隐藏”。它不是状态字段，不占用 Agent 图标/进度槽，不随 hover 消失，
  不把整行降为低对比度。宽度不足先截断标题，极窄时至少保留眼睛划线、可访问名称与提示。即使关闭 Status 字段也要标记。
- 隐藏行保留 Close，移除 Hide。点击正文、“已隐藏”标记或按 Enter 时，只恢复并聚焦该窗格。放不下时保留当前布局并提示使用“单独显示”。
  更新 `SidebarLayoutResources.xaml`、`_updatePaneRowVisuals`、焦点边距和尾部按钮槽；鼠标移入不应挤动标题或误点相邻按钮。
- [TabStrip.cpp](../../../src/cascadia/TerminalApp/TabStrip.cpp) 的 `PaneDismissActionsEnabled=false` 目前隐藏关闭按钮。
  标题栏上线时解除此处限制。`TerminalPage.cpp` 同名常量控制另一处终端右键菜单，不能顺带开放无关入口。
- 组标题标出隐藏数。分组折叠、侧栏收起或筛选挡住提醒来源时在 Tab 保留需处理/未读提示；展开后按真实投影行计算
  `HeaderProgressProjectedToPaneRows` 和 `UnreadActivityProjectedToPaneRows`，避免重复或遗漏。保留按原字段搜索的行为。

### 6.3 窗格拖动

[TerminalPage.PaneDrag.cpp](../../../src/cascadia/TerminalApp/TerminalPage.PaneDrag.cpp) 在窗口内处理指针捕获。
Sidebar 子行和画布标题使用同一套动作，隐藏和关闭按钮不属于拖动区。鼠标或笔移动达到 5 DIP 才进入拖动；
未过阈值按普通单击处理，过阈值后取消也不触发恢复。触摸保留原有滚动和点击。Esc、丢失捕获、窗口失活或切换标签布局时取消。

- 拖到同一标签的另一子行或画布窗格：交换两个真实叶节点，分屏方向和比例不变，显隐跟内容走。
- 拖到侧边栏另一个标签的标题：在目标标签的可见来源终端旁分屏。拖到具体子行则以该子行为分屏目标，不依赖当前焦点。
- 同标签交换保持当前活动窗格。跨标签移动可见窗格后切换到目标标签并聚焦被移动的窗格；移动隐藏窗格则保留隐藏原因，不切换标签。两者都会展开目标侧边栏分组。
- 只在松手时提交。校验所属标签、内容、连接、落点和可分屏尺寸，拒绝自身、同标签的组标题、助手、设置和历史记录。不经系统剪贴板、跨窗口传输或进程重启。
- 拖动只更新指针旁的操作提示和目标框。画布优先复用上一次命中的叶并复核实时边界。侧边栏只命中已显示的行；同一个窗格的行与画布分别计算边界。松手前不对终端施加尺寸变更。

### 6.4 资源与键盘

- 在 `TerminalApp/Resources/{en-US,zh-CN}/Resources.resw` 添加 Hide、Hidden、最后可见叶提示、各菜单计数、
  恢复位置提示、空间不足和预览描述。已有 `PaneClose`、`VerticalTabsHistoryStatusWorking` 等复用原资源。
  计数、标题、状态用整句格式化资源，不能把英文状态字符串当作业务标志。
- 普通标题栏和子行在键盘聚焦时必须能访问操作，不能只在鼠标悬停时创建按钮。按钮提供带目标标题和位置的 UIA 名称；
  隐藏行的 `AutomationName` 和 `ActivationAutomationName` 都包含“已隐藏”、当前状态和单击恢复的说明；标题栏 `HelpText` 提示拖动操作。
  当隐藏导致当前按钮消失，键盘焦点留在同一子行；关闭后移至相邻行或所属标签，不发送 Enter 到 Shell。

## 7. 横向模式：实时布局图标

### 7.1 不是截图，也不是只显示最忙的一个 Pane

每个终端标签都有自己的实时图标，包括后台标签和只有一个普通叶的标签。小图不捕获屏幕、不读缓冲、不启动渲染器或新进程。
悬停或键盘聚焦时放大的是同一份数据，不切换标签。缩略图只展示信息；单击、拖动、双击重命名、右键操作仍由 Tab 处理。

| 视觉维度 | 规则 |
| --- | --- |
| 位置 | 完整树中的方向、顺序和保存的分隔比例。隐藏、恢复、焦点切换、zoom 和状态变化不重排格子。 |
| 活动 | 空闲/未报告为中性灰，工作中绿色，需输入/阻塞/Attention 琥珀色，错误红色，已完成蓝色，暂停紫色。未报告不写成“空闲”。 |
| 显隐 | 可见为实心，隐藏为同状态色描边和斜纹、内部留空。不能把隐藏格统一变灰，也不能仅降低透明度。 |
| 焦点 | 放大图用对比色内边框标出该 Tab 的活动普通叶，不遮蔽状态；隐藏格不显示焦点。 |
| 识别 | 空间允许时使用终端符号、播放、感叹号、叉、勾和暂停符号。放大图用编号关联列表，重复标题仍能定位。 |

作为示例，B 从 Working 变成 Blocked 时，右上角的绿斜纹变为黄斜纹；恢复 B 后改为黄色实心。其他三个格子的边界完全不动。

### 7.2 从树计算像素，不读取 ActualWidth/ActualHeight

在纯 C++ 的 `PaneLayoutPreview.h` 中实现几何计算，输入为逻辑树和目标像素矩形。隐藏及后台控件可能没有有效尺寸，
只能使用 `_desiredSplitPosition`（第一子树份额），不能从可见画布倒推。移除助手后仅余的单支直接占满；**不剪掉隐藏普通叶**。

```text
measure(leaf) = (m, m)
measure(Vertical, a, b)   = (a.w + gap + b.w, max(a.h, b.h))   // 左右，切 x
measure(Horizontal, a, b) = (max(a.w, b.w), a.h + gap + b.h)   // 上下，切 y

place(split, rect):
    axis = split == Vertical ? x : y
    available = length(rect, axis) - gap
    a = clamp(round(available * firstFraction), min(first, axis), available - min(second, axis))
    b = available - a
    place(first,  起点不变、沿 axis 长度为 a 的矩形)
    place(second, 起点沿 axis 前移 a + gap、长度为 b 的矩形)
```

- 小图使用 `TabViewItemHeaderIconSize` 的原生槽位（原型 16×16 DIP，格子区 16×14），放大图参考 280×144 DIP。
  按 `XamlRoot.RasterizationScale` 转物理像素。自底向上算 `measure`，可容纳后才 `place`，避免出现反向 clamp。
  余数给第二支，保证无越界、重叠或最后一格丢失。无效比例只在绘图时回退 0.5，不写回分屏树。
- 小图优先每叶至少 3 像素、间隔 1 像素，深分屏依次尝试 `(2,1)`、`(2,0)`、`(1,0)`。必要时牺牲比例精度，
  不牺牲叶的顺序；小到画不下斜纹时使用同色空心或缺角。几何只受结构、比例、图标尺寸和 DPI 影响。
- 若某轴连每叶 1 像素都放不下，按树序改用等面积网格并标出密集模式。超过物理像素总数才允许把连续叶分桶，
  桶保留最高优先提醒与包含隐藏叶的标记，不截掉后半棵树。放大预览独立重新排版，并总是提供完整的逐叶文本清单，
  过长时允许在可访问的详情视图滚动；不能假装单个像素能同时区分任意数量的状态。

### 7.3 接入原生图标槽

1. 横向用 `MUX::TabViewItem`。Compact 会折叠未选中项的整个 `ContentPresenter`，因此**不能**只在标题文字前加一块 Canvas。
   扩展 [TabHeaderControl.cpp](../../../src/cascadia/TerminalApp/TabHeaderControl.cpp) 的 `_AttachProgressToNativeIconSlot`，
   让 `IconBox.Child` 的宿主 Grid 同时拥有 `IconControl`、既有进度/提醒层和一个只读 `PaneMap` 层。
2. 在 `Tab::_UpdateIconVisibility` 与模板初始化共用一份槽位决策。`TabHeaderPresentation.IconSource` 始终保留原身份图标，
   绝不把小图或占位源写进 Sidebar。多叶用现有空 `_progressIconSource` 保留原生槽，隐藏原 `IconControl` 和聚合进度圈，
   显示地图。单叶使用一格，允许在格内复用身份图标或原进度反馈。`IconStyle::Hidden` 仍抑制身份图标，不抑制活动提示。
3. 不改 `GetCombinedTaskbarStateWithContentId()`、Windows 任务栏、通知、锁定、广播、Pin 和 Keep Running 语义。
   多叶时铃铛和 Compact 未读提示使用预留边缘标识，不整图替换；有助手独占的提醒在 Tab 层标明，不能伪装成某普通叶的状态。
4. 固定尺寸 `Canvas` 里复用一张按物理像素绘制的 `WriteableBitmap`；单叶在身份图标下加状态色条，多叶绘制完整分屏。无需每格单独创建 `TermControl`、`ProgressRing` 或计时器。
   `IsHitTestVisible=false`，装饰层 `AccessibilityView=Raw`。`Loaded` 或模板更换时从旧父级移除后再挂，检查幂等；
   `Unloaded` 撤销模板/DPI 观察。横竖切换、拖拽、重建后从最新模型刷新，每个视图独占自己的 UIElement。
5. 扩展 `Tab::_UpdateToolTip`，保留标题、快捷键、原状态详情。横向使用独立的放大图及清单，按树序列出
   `编号 / 标题 / 活动与进度 / 已隐藏 / 是否当前`。打开期间原地更新，关闭释放视图。不要改变 Sidebar 已用的
   `ToolTipBody` / `ToolTipTextForKeyChord` 文本契约。`_UpdateAutomationName` 和 HelpText 给出总数、隐藏数、需处理数及逐叶描述。
   无法解析模板槽时保留原图标和文字清单，不使 Tab 消失。

## 8. 更新时机、转移与测试

### 8.1 事件驱动，后台标签也更新

不能把状态计算挂在 `_RefreshTabStripPaneItemsCore` 内：该函数在横向模式直接返回。把快照生成放在两种布局之前。
`Tab` 持有最近发布的版本，`TerminalPage` 调度更新。几何与状态的失效源分开：

| 失效来源 | 做什么 |
| --- | --- |
| 分拆、关闭、提升、Attach/Detach、Swap、旋转 | 重建树、编号与边界，一次发布；旧 ID 退出缓存。 |
| `Pane::_Resize`、`_splitterPointerMoved` 和释放/取消 | 当前修改比例不一定触发 `StructureChanged`，需补轻量几何通知。拖动期间每帧最多提交一次，结束补最后一帧，不重读 OSC。 |
| 隐藏/恢复、活动叶变化、zoom | 重新投影画布、更新标记和命令可用性，不重新分配小图中的矩形。 |
| `ProgramStatusChanged`、有效旧式进度、`_ApplyAgentSessionStatusDelta`、完整快照、未读变化、连接退出/重启 | 按所有者、连接和版本校验后更新对应叶；不依赖 Sidebar、Rich Tab 元数据开关或 `IsSelected`。 |
| 主题、高对比、DPI、模板、布局模式 | 复用逻辑数据，重算画刷/物理像素和槽位。用 ThemeResource 与系统高对比色；文本、形状和显隐纹理不可只靠颜色。 |

同一 Tab 只排一个待执行 UI 刷新。只合并绘制，不丢弃原始进度回执和状态转换。按布局版本、取整后的矩形和显示状态去重，
单纯百分比变化不改变小图几何。不可见/未实例化的 Tab 保留模型，重新加载时补画。禁止每帧扫描所有 Tab、轮询 WTA 或解析终端输出。
程序提供的标题和消息按已有 `DisplayText`、长度限制和双向隔离规则作为纯文本呈现，不解释 XAML、链接或命令。

### 8.2 活体转移与持久化

- 同窗口移动分屏时让原因跟内容走，源和目标各修复一次投影。转移普通组时保留组内隐藏叶，拒绝全隐藏的插入目标。
- `_AttachTransferredContent` 在所有 split 完成后、最终 `FocusPane` / zoom 前恢复普通叶显隐。用转移事务保留的控件内容身份
  建立新旧叶映射，不重用旧的 Tab 内编号。只对已验证且一一匹配的内容应用，检查显隐版本；失败则回滚，不先改源树。
- `RestoreKeptTabState` 从单 `_hiddenPane` 路径改为复用上述批量映射。整 Tab 移窗和 Keep Running 重接保存原因，
  助手仍走独立 stash 协议。冷启动、复制 Tab 不持久化普通叶隐藏原因，不改变已有的助手会话恢复。

### 8.3 建议提交顺序与完成标准

| 顺序 | 代码与测试 | 必须证明 |
| --- | --- | --- |
| 1 | `Pane`、`Tab`、纯 C++ 布局计算和 [ut_app](../../../src/cascadia/ut_app) | 任意嵌套、极端比例、两兄弟同时隐藏、只恢复其一、隐藏后再分屏/关闭、最后可见叶保护。隐藏前后图标格坐标逐项相等。 |
| 2 | `TerminalPage` 和 `ProgramStatusPresentationTests.cpp` | 覆盖第 3 节矩阵、程序状态关闭时的回退、菜单竞态、相同标题的不同连接和重连旧事件。 |
| 3 | `PaneHeaderTemplate`、`TabStrip`、Tab 菜单与本地化资源 | 侧边栏隐藏行单击恢复、独立关闭、只读取消、键盘/中键、后台 Tab、展开/折叠、切换筛选；从两处标题拖动时验证交换、跨 Tab 移动和取消。 |
| 4 | `TabHeaderControl`、原生图标槽与 [TabTests.cpp](../../../src/cascadia/LocalTests_TerminalApp/TabTests.cpp) | Equal、SizeToContent、Compact 的前后台标签、卸载重建、横竖往返、铃铛/未读、改变 DPI、明暗和高对比，均无格子丢失或重复父级。 |
| 5 | `TabManagement`、协议、转移与 [E2E](../../../test/e2e/tests) | 隐藏期间真实输出和 OSC 继续，恢复同一连接及滚动缓冲，无广播误输入。整 Tab 转移、回滚、后台重接和预热助手互不干扰。 |

更新原来断言隐藏行消失的 `SessionAttentionUnreadIsPaneLocal` 和 `VerticalTabExpandedGroupKeepsHeaderProgressForHiddenWinningPane`，
以及断言 `PaneCloseButton` 总是折叠的用例。保留 `HorizontalCompactProgressSurvivesDeselection` 的单窗格回归，
另加多窗格地图版本。测试 `InOrderFocusSkipsHiddenNormalGroup` 时区分叶的隐藏原因和空子树缓存，不牺牲原先的不可导航性。

用 `Feature.ProgramStatus`、`Feature.ProgramStatusPromptLifecycle`、`Feature.PaneProgress`、`Feature.MultiPane`
和 `Feature.AgentPaneLifetime` 的真实连接夹具补一组跨布局场景。UIA 检查可访问名称、操作和身份，像素截图核对格子边界、斜纹和颜色。
按 [独立 worktree 部署说明](../../dev-worktree-package.md) 验证原生包；浏览器原型只验证交互，不是 ConPTY、XAML 或 ACP 的验证结果。
