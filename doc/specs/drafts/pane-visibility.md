# Pane visibility and live layout icons

**Hiding changes the canvas, not membership in a tab.**
The sidebar and the horizontal tab icon show
all ordinary panes, including hidden ones. Closing a pane removes it from both.

[Implementation plan and acceptance tests (中文)](pane-visibility-implementation.zh-CN.md) ·
[Design review (中文)](pane-visibility-review.zh-CN.md) ·
[Interactive prototype](pane-visibility-preview.html) (open the local file in a browser)

![The same four-pane tab in both layouts. B is hidden and waiting, C is visible and working, and D is hidden and done.](pane-visibility-preview.png)

The two layouts are shown side by side for comparison. The prototype uses
simulated activity. Its separate magnifier, status selectors and ratio slider
are inspection tools, not new controls in Terminal.

## Native examples

[Before and after in both tab layouts](pane-visibility-native.png) ·
[Ten-second recording of hide and restore](pane-visibility-restore.mp4)

These captures use real PowerShell panes with sample tasks. With Build and
Tests hidden, Build reports that it needs input. Activating its sidebar row
through UI Automation restores Build without revealing Tests. The recording
shows the native controls, not the separate browser prototype or a mouse drag.

## Example

A is an interactive shell. B and C are agents in ordinary terminal panes.

```text
Canvas before        Hide running panes     B requests input     Restore B
+-------+-------+    +---------------+       +---------------+    +-------+-------+
|       |   B   |    |               |       |               |    |       |       |
|   A   +-------+    |       A       |       |       A       |    |   A   |   B   |
|       |   C   |    |               |       |               |    |       |       |
+-------+-------+    +---------------+       +---------------+    +-------+-------+
```

All three sidebar rows survive. B changes from **Hidden · Active** to
**Hidden · Waiting for input** without interrupting typing in A. Click B's
**Hidden** badge to restore it and start typing there. C stays hidden until
restored separately or through the tab menu.

## Interaction

- **Hide** removes the pane from the canvas only. Keep the same content,
  connection, last valid terminal size, scrollback, output processing, OSC
  updates and session routing. Hiding does not close, relaunch or detach the
  terminal, and does not opt the tab into [retention](../tab-keep-running.md).
- With two or more ordinary leaves, give every visible leaf a compact XAML
  title row with its sidebar title, Hide and Close. Keep the last visible row
  while siblings are hidden; omit the bar in a true singleton. Reserve space
  in layout and minimum-size calculations; never cover terminal cells.
  Truncate the title before the buttons. Provide distinct
  tooltips, keyboard actions and accessible names. Clicking either button must
  not first activate its target.
- Keep each hidden row in the sidebar in its original order. Give it a persistent
  crossed-eye **Hidden** label next to the title, independent of status text,
  hover and selection. Retain progress, unread indicators and Close; do not
  show Hide or an extra Restore button on that row. Click the row or its
  **Hidden** badge to restore and focus just that pane. Keyboard and UIA
  activation use the same action. Count hidden children when
  deciding whether the tab is a group, even with one pane on the canvas.
  Explicit search, scope and group expansion still apply equally to both kinds
  of row; hiding alone must never filter a row or collapse a group.
- **Close** targets the named pane, not the focused one. Reuse confirmation,
  read-only checks and close-on-exit policy. A closed pane disappears from the
  restore list. An exited pane retained by its profile can still show its output.
- The **owning tab's context menu** provides all restore commands, including
  keyboard invocation, horizontal tabs and the collapsed sidebar. Show **Hide
  running panes (N)** and **Restore hidden panes (M)** with one item per hidden
  pane and **Restore all**. Use pane position, title and status to disambiguate
  duplicates. The list is independent of sidebar search and Agents-only filters.
  **Restore batch-hidden panes** leaves manually hidden panes alone. Remember
  the hide reason; never recheck activity to decide which panes to restore.
  **Show only this pane** is the recovery path when two panes cannot fit.
  It reveals exactly one target and hides the other visible panes as a single
  operation. Existing hidden siblings retain their original hide reasons.
  When the tab bar is unavailable, the existing visibility command can open
  the same menu anchored to the canvas.
- Continue signaling completion, errors and requests for input on hidden rows.
  When rows are not displayed, surface attention and the hidden count on the tab.
  Status changes alone never rearrange panes, steal focus or acknowledge results.

## Dragging a pane

Drag a sidebar pane row or the pane's own title. Drop on another pane in the
same tab (on the canvas or its sidebar row) to swap their positions without
changing divider ratios. Drop on another tab's header in the sidebar to split
its active ordinary terminal, or on a particular child row to split that pane.
Swapping keeps the active pane. Moving a visible pane between tabs selects the
destination and focuses the moved pane. Moving a hidden pane expands the target
group but keeps the pane hidden and the selected tab unchanged. Both retain
the live connection and its contents. Press Escape or release outside a valid
target to cancel without closing a session, moving a tab or creating a window.

## Horizontal tab preview

Each terminal tab, selected or not, has a live layout icon. Use the full split
**tree**, not a screenshot or the measured rectangles of visible controls.
A vertical split divides the icon left/right; a horizontal split divides it
top/bottom. Follow each divider's saved ratio within the pixel budget. A single
pane occupies one tile. Nonterminal tabs such as Settings keep their icons.

| Cue | Meaning |
| --- | --- |
| Position and size | The pane's place in the complete layout, including hidden siblings. |
| Gray, green, amber, red, blue, violet | Neutral, working, needs input/attention, error, completed, paused. Use theme brushes and shapes, not color alone. |
| Filled tile vs. outlined, hatched tile | Visible vs. hidden. Keep status color in both states. Hidden is not Idle. |
| Outline on the enlarged preview | The active visible pane within that tab, not necessarily the selected tab. |

Hiding, restoring and zooming must not move tiles. Split, close, swap, rotate,
move and resize update the geometry. Activity updates repaint only the affected
tab. Never show one winning spinner in place of a multi-pane map. Preserve the
existing Windows taskbar aggregation separately.

Hovering or keyboard-focusing a tab shows the same layout at a readable size
with a keyed list of pane titles, status and Hidden markers. Include all leaves
in this view even when a tiny icon cannot distinguish them. This is read-only:
leave tab selection, dragging, renaming and menu invocation with the tab. No
terminal pixels, prompts or output are captured. Use the tab menu for restore
commands or activate a hidden row in the sidebar.

## What counts as running?

**Hide running panes** is a one-shot operation on the right-clicked tab, not a
policy. At invocation, evaluate each non-hidden terminal independently, even if
status text is turned off. Disable the command when there are no eligible targets.

Use the same effective **Working** state as pane status. Share the resolution
behind `TerminalPage::_ProgramPaneStatus` and `ProgramStatusPresentation::Reduce`
for a **single pane**, including [OSC 7501](../../program-status.md) and canonical
hook/ACP activity. Preserve the [existing fallback rules](../hybrid-agent-session-tracking.md)
for legacy OSC 9;4: only admitted normal/indeterminate activity (1/3) counts,
never paused, error, cleared or suppressed progress. Do not revive old progress
after a prompt or connection change.

A pane can have both a working and a blocked task. Use the winning category,
not `workingPanes != 0`, a spinner, a title, a live process or tab-wide status.
Input requests, blocked work, attention and effective errors stay visible. A
retained result alongside ongoing work remains discoverable. Recheck at click
time so a permission request arriving while the menu is open is not hidden.

## Agreed v1 behavior

| Decision | Behavior |
| --- | --- |
| All visible ordinary panes are running | Keep the active ordinary pane, otherwise the most recently used visible one. Disable hiding the last visible ordinary pane. |
| The last visible pane closes, exits with auto-close, or moves away | If hidden ordinary panes remain, reveal the most recently used survivor. Do not close the tab or the other sessions. This is a fallback, not a status-triggered restore. |
| Focus | If the focused pane disappears, prefer a visible MRU neighbor. Restoring one selects that pane; Restore-all preserves focus. A background tab's menu does not switch tabs, but explicitly activating a sidebar row does. |
| Hidden targets | Exclude them from navigation, broadcast keys/text/paste, and **Close other panes**. Whole-tab close still covers them under existing confirmation and retention policies. |
| Built-in AI assistant | Native agent CLIs are ordinary terminals. Keep the auxiliary `AgentPaneContent` bar, prewarm and stash/toggle independent. Restore-all must not open a prewarmed helper. |
| Lifetime | Preserve visibility for live whole-tab moves and keep-running reattachment. Do not persist ordinary hiding across a cold restart in v1. |

## Implementation and regression checks

- `TabStrip.cpp` and the pane header use the targeted `_ClosePaneFromTabStrip`
  path. Recheck `StableId`, `ContentId`, connection and close scope after
  dialogs. A group selection is a set of leaves, not a missing active ID.
- `PanePresentation.h` plans changes and computes layout rectangles.
  `Tab.Panes.cpp` applies them to the complete tree. `Pane.Visibility.cpp`
  projects zero, one or two visible branches, preserving the split ratios.
  `Tab.PaneChrome.cpp` owns the title row, live icon and on-demand preview.
- Keep `GetVisiblePaneSnapshot()` for visible-only consumers. Share a full
  snapshot between the sidebar and horizontal preview, and update existing rows
  in `TabStrip::SetPaneItems`. For compatibility, `togglePaneVisibility` with
  multiple independent targets opens the tab's restore list. Explicit protocol
  `focus_pane` only reveals the requested pane.
- Use the horizontal `TabViewItem` native leading icon slot, not just the
  header content: WinUI Compact conceals the entire unselected header. Extend
  `TabHeaderControl::_AttachProgressToNativeIconSlot` and `Tab::_UpdateIconVisibility`
  together. Keep the sidebar's identity source separate from preview visuals.
- Exercise the example above with identical titles, a hidden exit, a new split
  while B and C are hidden, and a close confirmation outstanding during a move.
  Check identity, live output, focus and proportions. Test working + blocked,
  OSC clear followed by fresh progress, no status, a stashed helper, broadcast
  input and collapsed/filtered sidebar recovery. Update `TabTests.cpp` cases that
  currently expect a collapsed close button or hidden rows to disappear.
