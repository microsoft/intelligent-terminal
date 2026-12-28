// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.
//
// This file contains the protocol bridge methods for TerminalPage.
// These methods are called by the TerminalProtocolComServer to query
// and mutate terminal state. They return typed WinRT structs across
// the DLL boundary.
//
// IMPORTANT: These methods are called from background threads (COM).
// All access to UI state must be marshaled to the UI thread via Dispatcher().
// Each method is a direct coroutine that uses co_await to switch threads.
// The ComServer calls .get() on the returned IAsyncOperation to block.

#include "pch.h"
#include "ContentManager.h"
#include "TerminalPage.h"
#include "SharedWta.h"
#include "AgentPaneLog.h"
#include "../../types/inc/utils.hpp"
#include "../TerminalSettingsAppAdapterLib/TerminalSettings.h"
#include "../inc/AgentSourceUtils.h"

#include <wil/resource.h>
#include <json/json.h>
#include <unordered_set>
#include "../TerminalProtocol/ProtocolParsing.h"

namespace ProtocolParsing = Microsoft::Terminal::Protocol::Parsing;

using namespace winrt;
using namespace winrt::Windows::Foundation;
using namespace winrt::Windows::UI::Core;
using namespace winrt::Microsoft::Terminal;
using namespace winrt::Microsoft::Terminal::Control;
using namespace winrt::Microsoft::Terminal::TerminalConnection;
using namespace winrt::Microsoft::Terminal::Settings::Model;
namespace Protocol = winrt::Microsoft::Terminal::Protocol;

namespace winrt::TerminalApp::implementation
{
    // Helper to get PID from a pane's terminal control connection.
    static uint32_t _getPidFromPane(const std::shared_ptr<Pane>& pane)
    {
        if (const auto termControl = pane->GetTerminalControl())
        {
            const auto conn = termControl.Connection();
            if (conn)
            {
                if (const auto conpty = conn.try_as<ConptyConnection>())
                {
                    const auto handle = conpty.RootProcessHandle();
                    if (handle)
                    {
                        return static_cast<uint32_t>(GetProcessId(reinterpret_cast<HANDLE>(handle)));
                    }
                }
            }
        }
        return 0;
    }

    // Get the connection SessionId for a terminal pane, or empty guid for non-terminal panes.
    static winrt::guid _getSessionIdFromPane(const std::shared_ptr<Pane>& pane)
    {
        if (const auto termContent = pane->GetContent().try_as<TerminalApp::TerminalPaneContent>())
        {
            if (const auto control = termContent.GetTermControl())
            {
                if (const auto conn = control.Connection())
                {
                    return conn.SessionId();
                }
            }
        }
        return {};
    }

    // These snapshot helpers are synchronous and must be called on the UI thread.
    static std::shared_ptr<Pane> _getProtocolSourcePane(const winrt::com_ptr<Tab>& tab)
    {
        auto pane = tab->GetActivePane();
        if (pane && pane->IsAgentPane())
        {
            if (const auto rootPane = tab->GetRootPane())
            {
                rootPane->WalkTree([&](const auto& candidate) {
                    if (candidate->IsSourceOfAgentPane())
                    {
                        pane = candidate;
                    }
                });
            }
        }
        return pane;
    }

    static Protocol::PaneInfo _getProtocolPaneInfo(const std::shared_ptr<Pane>& pane, const TerminalApp::ContentManager& manager)
    {
        Protocol::PaneInfo info{};
        info.IsAgentPane = pane->IsAgentPane();
        info.Pid = _getPidFromPane(pane);

        TerminalApp::TerminalPaneContent termContent{ nullptr };
        if (const auto terminal = pane->GetContent().try_as<TerminalApp::TerminalPaneContent>())
        {
            termContent = terminal;
        }
        else if (const auto agent = pane->GetContent().try_as<TerminalApp::AgentPaneContent>())
        {
            termContent = agent.GetTerminalContent();
        }
        if (termContent)
        {
            info.Title = termContent.Title();
            const auto profile = termContent.GetProfile();
            info.Profile = profile ? profile.Name() : L"";
        }

        if (const auto control = pane->GetTerminalControl())
        {
            const auto settings = control.Settings();
            info.Cwd = winrt::hstring{ ::Microsoft::Terminal::AgentSource::ResolvePaneCwd(
                std::wstring_view{ control.WorkingDirectory() },
                control.WorkingDirectoryReportedByShell(),
                std::wstring_view{ settings.Commandline() },
                std::wstring_view{ settings.StartingDirectory() }) };
            info.Shell = control.ShellName();
            info.ShellVersion = control.ShellVersion();
            info.NativeAgentProviderId = winrt::get_self<ContentManager>(manager)->NativeAgentProviderId(control.ContentId());
        }
        return info;
    }

    uint32_t TerminalPage::TabCount() const
    {
        return [this]() -> IAsyncOperation<uint32_t> {
            co_await wil::resume_foreground(Dispatcher());
            co_return NumberOfTabs();
        }().get();
    }

    Windows::Foundation::IReference<uint32_t> TerminalPage::FocusedTabIndex() const
    {
        return [this]() -> IAsyncOperation<Windows::Foundation::IReference<uint32_t>> {
            co_await wil::resume_foreground(Dispatcher());
            const auto idx = _GetFocusedTabIndex();
            if (idx.has_value())
            {
                co_return Windows::Foundation::IReference<uint32_t>(idx.value());
            }
            co_return nullptr;
        }().get();
    }

    // ============================================================================
    // Queries — return typed WinRT structs
    // ============================================================================

    IAsyncOperation<Windows::Foundation::Collections::IVector<Protocol::ProfileInfo>> TerminalPage::GetProtocolProfiles()
    {
        auto strong = get_strong();
        co_await wil::resume_foreground(Dispatcher());

        auto profiles = winrt::single_threaded_vector<Protocol::ProfileInfo>();
        const auto defaultProfile = _settings.GlobalSettings().DefaultProfile();
        for (const auto& profile : _settings.ActiveProfiles())
        {
            Protocol::ProfileInfo info{};
            info.Id = profile.Guid();
            info.Name = profile.Name();
            info.IsDefault = info.Id == defaultProfile;
            info.AgentId = profile.AgentProfileId();
            profiles.Append(info);
        }
        co_return profiles;
    }

    IAsyncOperation<Protocol::PaneInfo> TerminalPage::GetProtocolActivePane()
    {
        auto strong = get_strong();
        co_await wil::resume_foreground(Dispatcher());

        Protocol::PaneInfo result{};

        const auto focusedTabIdx = _GetFocusedTabIndex();
        if (!focusedTabIdx.has_value())
            co_return result;

        const auto tab = _tabs.GetAt(focusedTabIdx.value());
        const auto tabImpl = _GetTabImpl(tab);
        if (!tabImpl)
            co_return result;

        const auto effectivePane = _getProtocolSourcePane(tabImpl);
        if (!effectivePane)
            co_return result;

        result = _getProtocolPaneInfo(effectivePane, _manager);
        result.SessionId = _getSessionIdFromPane(effectivePane);
        result.TabId = focusedTabIdx.value();
        result.IsActive = true;
        co_return result;
    }

    // Keep UI-owned references in the caller's apartment; only immutable text
    // and limits cross into the background operation.
    static IAsyncOperation<Protocol::PaneContext> _buildBoundedPaneContext(
        hstring text,
        int32_t maxLines,
        int32_t maxCharacters,
        bool lastCommand)
    {
        co_await winrt::resume_background();

        const auto utf8 = winrt::to_string(text);
        const auto bounded = lastCommand
            ? ProtocolParsing::BuildBoundedCommand(utf8, maxLines, maxCharacters)
            : ProtocolParsing::BuildBoundedBufferTail(utf8, maxLines, maxCharacters);
        Protocol::PaneContext result{};
        result.Content = winrt::to_hstring(bounded.content);
        result.LineCount = bounded.lineCount;
        result.Truncated = bounded.truncated;
        co_return result;
    }

    Json::Value TerminalPage::_SnapshotPaneOwnership() const
    {
        // KeptTabs includes groups being restored, unlike the visible group list.
        std::unordered_set<void*> kept;
        for (const auto& tab : _manager.KeptTabs(*this))
        {
            kept.emplace(winrt::get_abi(tab));
        }

        Json::Value owners{ Json::arrayValue };
        const auto window = _WindowProperties ? _WindowProperties.WindowId() : 0;
        for (const auto& tab : _RuntimeTabs())
        {
            const auto impl = _GetTabImpl(tab);
            const auto root = impl ? impl->GetRootPane() : nullptr;
            if (!root)
            {
                continue;
            }
            const auto background = kept.contains(winrt::get_abi(tab));
            root->WalkTree([&](const auto& pane) {
                if (!pane->GetContent() || pane->IsAgentPane())
                {
                    return;
                }
                const auto id = _getSessionIdFromPane(pane);
                if (id != winrt::guid{})
                {
                    Json::Value owner;
                    owner["session_id"] = winrt::to_string(::Microsoft::Console::Utils::GuidToPlainString(id));
                    owner["window_id"] = static_cast<Json::UInt64>(window);
                    owner["is_background_tab"] = background;
                    owners.append(std::move(owner));
                }
            });
        }
        return owners;
    }

    IAsyncOperation<hstring> TerminalPage::GetProtocolPaneOwnership(uint64_t deadline)
    {
        auto strong = get_strong();
        // The page owns the slot, so reconnecting clients can't queue work behind a hung UI.
        while (_paneOwnershipPending.test_and_set())
        {
            // An expired dispatch still owns the slot until the UI resumes.
            // Wait off the UI thread without posting another dispatcher item.
            if (GetTickCount64() >= deadline)
            {
                co_return L"[]";
            }
            co_await winrt::resume_after(std::chrono::milliseconds{ 10 });
        }
        const auto release = wil::scope_exit([this] { _paneOwnershipPending.clear(); });
        if (GetTickCount64() >= deadline)
        {
            co_return L"[]";
        }
        co_await wil::resume_foreground(Dispatcher());
        if (GetTickCount64() >= deadline)
        {
            co_return L"[]";
        }
        Json::StreamWriterBuilder writer;
        writer["indentation"] = "";
        co_return winrt::to_hstring(Json::writeString(writer, _SnapshotPaneOwnership()));
    }

    IAsyncOperation<bool> TerminalPage::GetProtocolPaneIsBackground(winrt::guid paneSessionId)
    {
        auto strong = get_strong();
        co_await wil::resume_foreground(Dispatcher());
        co_return paneSessionId != winrt::guid{} && _manager.KeptGroupForPane(paneSessionId) != winrt::guid{};
    }

    IAsyncOperation<Protocol::PaneContext> TerminalPage::GetProtocolPaneContext(
        winrt::guid sourceSessionId,
        bool hasExplicitSource,
        int32_t maxLines,
        int32_t maxCharacters)
    {
        auto strong = get_strong();
        co_await wil::resume_foreground(Dispatcher());

        Protocol::PaneContext result{};
        const auto runtimeTabs = _RuntimeTabs();
        std::shared_ptr<Pane> targetPane;
        uint32_t targetTabIndex = UINT32_MAX;
        const char* missingReason = "no_focused_tab";

        if (hasExplicitSource)
        {
            for (uint32_t tabIndex = 0; tabIndex < runtimeTabs.size() && !targetPane; ++tabIndex)
            {
                const auto tabImpl = _GetTabImpl(runtimeTabs.at(tabIndex));
                const auto rootPane = tabImpl ? tabImpl->GetRootPane() : nullptr;
                if (rootPane)
                {
                    targetPane = rootPane->FindPaneBySessionId(sourceSessionId);
                    if (targetPane)
                    {
                        targetTabIndex = tabIndex;
                    }
                }
            }
        }
        else if (const auto focusedTabIndex = _GetFocusedTabIndex())
        {
            targetTabIndex = focusedTabIndex.value();
            missingReason = "tab_unavailable";
            if (const auto tabImpl = _GetTabImpl(runtimeTabs.at(targetTabIndex)))
            {
                missingReason = "no_active_pane";
                targetPane = _getProtocolSourcePane(tabImpl);
            }
        }

        const auto sessionId = targetPane ? _getSessionIdFromPane(targetPane) : winrt::guid{};
        const auto logFailure = [&](const char* reason) noexcept {
            try
            {
                _agentPaneLog(fmt::format("pane_context_unavailable reason={} server_pid={} window_id={} tab_index={} explicit_source={} source_session={} selected_session={}",
                                          reason,
                                          GetCurrentProcessId(),
                                          _WindowProperties.WindowId(),
                                          targetTabIndex,
                                          hasExplicitSource,
                                          winrt::to_string(winrt::to_hstring(sourceSessionId)),
                                          winrt::to_string(winrt::to_hstring(sessionId))));
            }
            catch (...)
            {
            }
        };
        if (!targetPane || sessionId == winrt::guid{} || targetPane->IsAgentPane())
        {
            // A per-window miss is expected; COM reports failure after searching all windows.
            if (!hasExplicitSource || targetPane)
            {
                logFailure(!targetPane               ? missingReason :
                           targetPane->IsAgentPane() ? (hasExplicitSource ? "agent_pane_selected" : "active_agent_without_source") :
                                                       "selected_pane_has_no_session");
            }
            co_return result;
        }

        auto paneInfo = _getProtocolPaneInfo(targetPane, _manager);
        paneInfo.SessionId = sessionId;
        paneInfo.TabId = targetTabIndex;

        if (const auto tabImpl = _GetTabImpl(runtimeTabs.at(targetTabIndex)))
        {
            const auto activePane = tabImpl->GetActivePane();
            paneInfo.IsActive = activePane && activePane->IsAgentPane()
                ? targetPane->IsSourceOfAgentPane()
                : activePane == targetPane;
        }

        const auto termControl = targetPane->GetTerminalControl();
        if (!termControl)
        {
            co_return result;
        }

        paneInfo.Rows = termControl.ViewHeight();
        paneInfo.Columns = termControl.ViewWidth();
        result.Pane = paneInfo;

        if (maxLines == 0 || maxCharacters == 0)
        {
            result.OutputSource = L"metadata_only";
            co_return result;
        }

        hstring lastCommand;
        try
        {
            lastCommand = termControl.ReadLastPromptBounded(maxLines + 1, maxCharacters + 1);
        }
        catch (...)
        {
            LOG_CAUGHT_EXCEPTION();
            result.FallbackReason = L"last_command_error";
        }

        if (!lastCommand.empty())
        {
            const auto bounded = co_await _buildBoundedPaneContext(
                lastCommand,
                maxLines,
                maxCharacters,
                true);
            result.Content = bounded.Content;
            result.OutputSource = L"last_command";
            result.LineCount = bounded.LineCount;
            result.Truncated = bounded.Truncated;
            result.HasMarks = true;
            co_return result;
        }

        result.OutputSource = L"buffer_tail";
        if (result.FallbackReason.empty())
        {
            result.FallbackReason = L"marks_unavailable";
        }
        const auto bufferTail = termControl.ReadBufferTail(maxLines + 1, maxCharacters + maxLines + 2);

        const auto bounded = co_await _buildBoundedPaneContext(
            bufferTail,
            maxLines,
            maxCharacters,
            false);
        result.Content = bounded.Content;
        result.LineCount = bounded.LineCount;
        result.Truncated = bounded.Truncated;
        co_return result;
    }

    IAsyncOperation<Windows::Foundation::Collections::IVector<Protocol::TabInfo>> TerminalPage::GetProtocolTabs()
    {
        auto strong = get_strong();
        co_await wil::resume_foreground(Dispatcher());

        auto tabs = winrt::single_threaded_vector<Protocol::TabInfo>();
        const auto focusedIdx = _GetFocusedTabIndex();
        const auto runtimeTabs = _RuntimeTabs();

        for (uint32_t i = 0; i < runtimeTabs.size(); ++i)
        {
            const auto tab = runtimeTabs.at(i);
            const auto tabImpl = _GetTabImpl(tab);
            if (!tabImpl)
                continue;

            Protocol::TabInfo info{};
            info.TabId = i;
            info.Title = tab.Title();
            info.IsActive = focusedIdx.has_value() && (focusedIdx.value() == i);
            // Count terminal panes only (those with a SessionId).
            uint32_t terminalPaneCount = 0;
            if (const auto rootPane = tabImpl->GetRootPane())
            {
                rootPane->WalkTree([&](const auto& pane) {
                    if (_getSessionIdFromPane(pane) != winrt::guid{})
                        terminalPaneCount++;
                });
            }
            info.PaneCount = terminalPaneCount;
            tabs.Append(info);
        }

        co_return tabs;
    }

    IAsyncOperation<Windows::Foundation::Collections::IVector<Protocol::PaneInfo>> TerminalPage::GetProtocolPanes(uint32_t tabIdFilter)
    {
        auto strong = get_strong();

        co_await wil::resume_foreground(Dispatcher());

        auto panes = winrt::single_threaded_vector<Protocol::PaneInfo>();
        const auto runtimeTabs = _RuntimeTabs();

        for (uint32_t tabIdx = 0; tabIdx < runtimeTabs.size(); ++tabIdx)
        {
            if (tabIdFilter != UINT32_MAX && tabIdx != tabIdFilter)
                continue;

            const auto tab = runtimeTabs.at(tabIdx);
            const auto tabImpl = _GetTabImpl(tab);
            if (!tabImpl)
                continue;

            const auto rootPane = tabImpl->GetRootPane();
            if (!rootPane)
                continue;

            const auto activePane = tabImpl->GetActivePane();
            const auto activeIsAgent = activePane && activePane->IsAgentPane();

            rootPane->WalkTree([&](const auto& pane) {
                if (!pane->GetContent())
                    return; // Skip branch nodes

                const auto sid = _getSessionIdFromPane(pane);
                if (sid == winrt::guid{})
                    return; // Skip non-terminal panes

                auto info = _getProtocolPaneInfo(pane, _manager);
                info.SessionId = sid;
                info.TabId = tabIdx;
                info.IsActive = activeIsAgent
                    ? pane->IsSourceOfAgentPane()
                    : (activePane == pane);

                if (const auto termControl = pane->GetTerminalControl())
                {
                    info.Rows = termControl.ViewHeight();
                    info.Columns = termControl.ViewWidth();
                }

                panes.Append(info);
            });
        }

        co_return panes;
    }

    IAsyncOperation<Protocol::PaneOutput> TerminalPage::ReadProtocolPaneOutput(winrt::guid sessionId, hstring source, int32_t maxLines)
    {
        auto strong = get_strong();
        const auto sourceStr = winrt::to_string(source);
        const auto sourceRoute = ProtocolParsing::ClassifyPaneOutputSource(sourceStr);
        const auto effectiveMaxLines = (maxLines <= 0) ? 200 : maxLines;

        co_await wil::resume_foreground(Dispatcher());

        Protocol::PaneOutput result{};

        // UI-thread work: find pane, read buffer.
        hstring fullBuffer;
        int32_t viewHeight = 0;
        for (const auto& tab : _RuntimeTabs())
        {
            const auto tabImpl = _GetTabImpl(tab);
            if (!tabImpl)
                continue;

            const auto rootPane = tabImpl->GetRootPane();
            if (!rootPane)
                continue;

            const auto foundPane = rootPane->FindPaneBySessionId(sessionId);
            if (!foundPane)
                continue;

            const auto termControl = foundPane->GetTerminalControl();
            if (!termControl)
                co_return result; // empty SessionId signals not-ready

            try
            {
                if (sourceRoute == ProtocolParsing::PaneOutputSource::LastPrompt)
                {
                    // Special path: return only the most recent completed
                    // shell prompt (command + output, bracketed by FTCS
                    // marks). Avoids leaking arbitrary trailing buffer
                    // content (older commands, secrets) to external agents.
                    result.SessionId = sessionId;
                    const auto lastPrompt = termControl.ReadLastPrompt();
                    auto lastPromptStr = winrt::to_string(lastPrompt);
                    if (lastPromptStr.empty())
                    {
                        // No OSC 133 marks (or no completed prompt yet) —
                        // signal so the caller can fall back to a line-count
                        // read. has_marks=false signals the caller to fall back.
                        result.HasMarks = false;
                        result.Content = L"";
                        result.LineCount = 0;
                        result.Truncated = false;
                        co_return result;
                    }
                    int32_t lineCount = 1;
                    for (auto ch : lastPromptStr)
                    {
                        if (ch == '\n')
                            ++lineCount;
                    }
                    result.HasMarks = true;
                    result.Content = winrt::to_hstring(lastPromptStr);
                    result.LineCount = lineCount;
                    result.Truncated = false;
                    co_return result;
                }

                fullBuffer = termControl.ReadEntireBuffer();
                viewHeight = termControl.ViewHeight();
            }
            catch (...)
            {
                co_return result; // empty SessionId signals error
            }

            result.SessionId = sessionId;
            break;
        }

        if (result.SessionId == winrt::guid{})
            co_return result; // not found

        // Move off UI thread for string processing.
        co_await winrt::resume_background();

        auto fullBufferStr = winrt::to_string(fullBuffer);
        std::vector<std::string> lines;
        std::istringstream iss(fullBufferStr);
        std::string line;
        while (std::getline(iss, line))
        {
            if (!line.empty() && line.back() == '\r')
                line.pop_back();
            lines.push_back(line);
        }

        if (sourceRoute == ProtocolParsing::PaneOutputSource::Screen)
        {
            const auto startIdx = lines.size() > static_cast<size_t>(viewHeight)
                                      ? lines.size() - viewHeight
                                      : 0;

            std::string content;
            int lineCount = 0;
            for (size_t i = startIdx; i < lines.size(); ++i)
            {
                if (!content.empty())
                    content += "\n";
                content += lines[i];
                lineCount++;
            }

            result.Content = winrt::to_hstring(content);
            result.LineCount = lineCount;
            result.Truncated = false;
        }
        else
        {
            const auto truncated = (static_cast<int32_t>(lines.size()) > effectiveMaxLines);
            const auto startIdx = truncated ? lines.size() - effectiveMaxLines : 0;

            std::string content;
            int lineCount = 0;
            for (size_t i = startIdx; i < lines.size(); ++i)
            {
                if (!content.empty())
                    content += "\n";
                content += lines[i];
                lineCount++;
            }

            result.Content = winrt::to_hstring(content);
            result.LineCount = lineCount;
            result.Truncated = truncated;
        }

        co_return result;
    }

    IAsyncOperation<Protocol::ProcessStatus> TerminalPage::GetProtocolProcessStatus(winrt::guid sessionId)
    {
        auto strong = get_strong();

        co_await wil::resume_foreground(Dispatcher());

        Protocol::ProcessStatus result{};

        for (const auto& tab : _RuntimeTabs())
        {
            const auto tabImpl = _GetTabImpl(tab);
            if (!tabImpl)
                continue;

            const auto rootPane = tabImpl->GetRootPane();
            if (!rootPane)
                continue;

            const auto foundPane = rootPane->FindPaneBySessionId(sessionId);
            if (!foundPane)
                continue;

            result.SessionId = sessionId;

            const auto termControl = foundPane->GetTerminalControl();
            if (!termControl)
            {
                result.State = L"unknown";
                co_return result;
            }

            const auto conn = termControl.Connection();
            if (!conn)
            {
                result.State = L"exited";
                co_return result;
            }

            const auto connState = termControl.ConnectionState();

            if (connState == ConnectionState::Connected)
            {
                result.State = L"running";
                result.Pid = _getPidFromPane(foundPane);
            }
            else
            {
                result.State = L"exited";
                if (const auto conpty = conn.try_as<ConptyConnection>())
                {
                    const auto handle = conpty.RootProcessHandle();
                    if (handle)
                    {
                        DWORD exitCode = 0;
                        if (GetExitCodeProcess(reinterpret_cast<HANDLE>(handle), &exitCode))
                        {
                            if (exitCode != STILL_ACTIVE)
                            {
                                result.ExitCode = static_cast<int32_t>(exitCode);
                                result.HasExitCode = true;
                            }
                        }
                        result.Pid = static_cast<uint32_t>(GetProcessId(reinterpret_cast<HANDLE>(handle)));
                    }
                }
            }

            co_return result;
        }

        co_return result; // empty SessionId = not found
    }

    IAsyncOperation<Protocol::SessionVariable> TerminalPage::GetProtocolSessionVariable(winrt::guid sessionId, hstring name)
    {
        auto strong = get_strong();

        co_await wil::resume_foreground(Dispatcher());

        Protocol::SessionVariable result{};

        for (const auto& tab : _RuntimeTabs())
        {
            const auto tabImpl = _GetTabImpl(tab);
            if (!tabImpl)
                continue;

            const auto rootPane = tabImpl->GetRootPane();
            if (!rootPane)
                continue;

            const auto foundPane = rootPane->FindPaneBySessionId(sessionId);
            if (!foundPane)
                continue;

            result.SessionId = sessionId;
            result.Name = name;

            const auto value = foundPane->GetSessionVariable(name);
            if (value.has_value())
            {
                result.Value = value.value();
                result.Exists = true;
            }
            else
            {
                result.Value = L"";
                result.Exists = false;
            }

            co_return result;
        }

        co_return result; // empty SessionId = not found
    }

    // ============================================================================
    // Mutations — return typed structs or bool
    // ============================================================================

    IAsyncOperation<bool> TerminalPage::SetProtocolSessionVariable(winrt::guid sessionId, hstring name, hstring value)
    {
        auto strong = get_strong();

        co_await wil::resume_foreground(Dispatcher());

        for (const auto& tab : _RuntimeTabs())
        {
            const auto tabImpl = _GetTabImpl(tab);
            if (!tabImpl)
                continue;

            const auto rootPane = tabImpl->GetRootPane();
            if (!rootPane)
                continue;

            const auto foundPane = rootPane->FindPaneBySessionId(sessionId);
            if (!foundPane)
                continue;

            if (value.empty())
                foundPane->RemoveSessionVariable(name);
            else
                foundPane->SetSessionVariable(name, value);
            co_return true;
        }

        co_return false;
    }

    // Resolves the pane whose profile a protocol-created tab should inherit.
    //
    // `wtcli new-tab` is frequently invoked *from* the agent pane — the session
    // picker resuming an agent CLI, delegate hand-off, and so on — so the tab's
    // active pane is often the agent pane itself. Its hidden "Agent Pane"
    // profile sets `closeOnExit: always`, and pinning that onto a brand-new
    // terminal tab makes the tab vanish the moment its command exits for *any*
    // reason, including a Ctrl+C (`STATUS_CONTROL_C_EXIT` is a non-zero exit
    // code, so the connection lands in `Failed`, not `Closed`). The pane going
    // away then takes the whole tab with it, because a lone agent pane
    // collapses its subtree (see `Pane::_CloseChildRoutine`).
    //
    // `_SourceTerminalProfileForTab` is what keeps the agent pane out of that
    // lookup — it resolves through `_SourceTerminalPaneForTab`, whose comment
    // in TerminalPage.cpp explains the ordering.
    IAsyncOperation<Protocol::TabCreationResult> TerminalPage::CreateProtocolTab(NewTerminalArgs args, bool background)
    {
        auto strong = get_strong();
        co_await wil::resume_foreground(Dispatcher());

        Protocol::TabCreationResult result{};

        // A protocol create_tab that carries a commandline but no profile would
        // otherwise resolve (via CascadiaSettings::GetProfileForArgs) to the
        // "Defaults" profile, whose panes are auto-closed on *any* process exit
        // — even a non-zero one. So a command that runs and exits (e.g. a
        // misconfigured delegate agent that prints "'x' is not recognized" and
        // exits with code 1) flashes the tab shut before the user can read the
        // error. Pin a real profile instead so its closeOnExit (automatic/
        // graceful) keeps a non-zero exit visible, exactly like a normally-
        // opened tab.
        //
        // Prefer the profile of the pane the user is currently working in, so a
        // delegate/agent tab opened from e.g. a WSL/Ubuntu session matches that
        // session (same intent as PR #366); fall back to the user's global
        // default profile when there is no focused terminal. Either way this is
        // never left empty — that's what re-introduces the auto-closing
        // "Defaults" profile.
        //
        // Scope this narrowly to the case that actually hits the bug: a
        // commandline with no explicit profile selection. A caller that omits
        // the commandline already lands on the user's real default profile (not
        // the auto-closing "Defaults"), and one that asked for a profile by name
        // or index must keep it — so those are left untouched. If the resolved
        // GUID somehow can't be matched, GetProfileForArgs falls back to the
        // same "Defaults" profile as before (no regression).
        if (args && !args.Commandline().empty() && args.Profile().empty() && !args.ProfileIndex())
        {
            auto profileGuid = _settings.GlobalSettings().DefaultProfile();
            if (const auto sourceProfile = _SourceTerminalProfileForTab(_GetFocusedTabImpl()))
            {
                profileGuid = sourceProfile.Guid();
            }
            args.Profile(::Microsoft::Console::Utils::GuidToString(profileGuid));
        }

        auto pane = _MakePane(args, nullptr);
        if (!pane)
            co_return result;

        const auto newTab = _CreateNewTabFromPane(pane, -1, /*openInBackground=*/background);
        if (!newTab)
            co_return result;

        _tabContent.UpdateLayout(); // Force synchronous terminal initialization

        // UpdateLayout can realize the vertical ListView and restore its
        // previous row selection. Reassert the
        // protocol-created foreground tab after layout has settled.
        if (!background)
        {
            _selectedTabItem(newTab.TabViewItem());
        }

        uint32_t newTabIdx{};
        if (!_tabs.IndexOf(newTab, newTabIdx))
            co_return result;

        const auto tabImpl = _GetTabImpl(newTab);

        result.TabId = newTabIdx;

        if (tabImpl)
        {
            const auto rootPane = tabImpl->GetRootPane();
            if (rootPane)
            {
                result.SessionId = _getSessionIdFromPane(rootPane);
                result.Pid = _getPidFromPane(rootPane);
            }
        }

        co_return result;
    }

    IAsyncOperation<Protocol::TabCreationResult> TerminalPage::SplitProtocolPane(winrt::guid sessionId, SplitDirection direction, float size, NewTerminalArgs args, bool background)
    {
        auto strong = get_strong();

        co_await wil::resume_foreground(Dispatcher());

        Protocol::TabCreationResult result{};

        for (uint32_t tabIdx = 0; tabIdx < _tabs.Size(); ++tabIdx)
        {
            const auto tab = _tabs.GetAt(tabIdx);
            const auto tabImpl = _GetTabImpl(tab);
            if (!tabImpl)
                continue;

            const auto rootPane = tabImpl->GetRootPane();
            if (!rootPane)
                continue;

            const auto foundPane = rootPane->FindPaneBySessionId(sessionId);
            if (!foundPane)
                continue;

            if (const auto id = foundPane->Id())
            {
                tabImpl->FocusPane(id.value());
            }

            const auto contentArgs = _PrepareSplitDirectory(tabImpl, args, false);
            auto newPane = _MakePane(contentArgs, nullptr);
            if (!newPane)
                co_return result;

            const auto newPanePid = _getPidFromPane(newPane);
            auto newPaneRef = newPane; // copy shared_ptr before move

            _SplitPane(tabImpl, direction, size, std::move(newPane), /*focusNewPane=*/!background);
            _tabContent.UpdateLayout(); // Force synchronous terminal initialization

            result.TabId = tabIdx;
            result.SessionId = _getSessionIdFromPane(newPaneRef);
            result.Pid = newPanePid;
            co_return result;
        }

        co_return result;
    }

    IAsyncOperation<bool> TerminalPage::CloseProtocolPane(winrt::guid sessionId)
    {
        auto strong = get_strong();

        co_await wil::resume_foreground(Dispatcher());

        for (const auto& tab : _RuntimeTabs())
        {
            const auto tabImpl = _GetTabImpl(tab);
            if (!tabImpl)
                continue;

            const auto rootPane = tabImpl->GetRootPane();
            if (!rootPane)
                continue;

            const auto foundPane = rootPane->FindPaneBySessionId(sessionId);
            if (!foundPane)
                continue;

            _HandleClosePaneRequested(foundPane);
            co_return true;
        }

        co_return false;
    }

    IAsyncOperation<bool> TerminalPage::SendProtocolInput(winrt::guid sessionId, hstring text)
    {
        auto strong = get_strong();
        // Replace \n with \r — shells expect carriage return (Enter key)
        // rather than line feed to execute commands.
        std::wstring input{ text };
        std::replace(input.begin(), input.end(), L'\n', L'\r');

        co_await wil::resume_foreground(Dispatcher());

        for (const auto& tab : _RuntimeTabs())
        {
            const auto tabImpl = _GetTabImpl(tab);
            if (!tabImpl)
                continue;

            const auto rootPane = tabImpl->GetRootPane();
            if (!rootPane)
                continue;

            const auto foundPane = rootPane->FindPaneBySessionId(sessionId);
            if (!foundPane)
                continue;

            const auto termControl = foundPane->GetTerminalControl();
            if (!termControl)
                co_return false;

            termControl.SendInput(winrt::hstring{ input });
            co_return true;
        }

        co_return false;
    }

    // Restore a kept tab if needed, then select the tab and its original pane.
    // History/session activation and recommendation execution share this path.
    IAsyncOperation<bool> TerminalPage::FocusProtocolPane(winrt::guid sessionId)
    {
        auto strong = get_strong();

        co_await wil::resume_foreground(Dispatcher());

        if (_windowPanesShutdown || _windowCloseAccepted)
        {
            co_return false;
        }
        const auto preserveHistory = std::exchange(_preserveSidebarHistory, true);
        const auto restoreHistoryBehavior = wil::scope_exit([&]() {
            _preserveSidebarHistory = preserveHistory;
        });
        if (const auto groupId = _manager.KeptGroupForPane(sessionId); groupId != winrt::guid{})
        {
            _agentPaneLog(fmt::format("focus_pane: reattaching kept tab={} pane={}",
                                      winrt::to_string(winrt::to_hstring(groupId)),
                                      winrt::to_string(winrt::to_hstring(sessionId))));
            THROW_HR_IF(E_ABORT, !RestoreKeptGroup(groupId));
        }

        for (const auto& tab : _tabs)
        {
            const auto tabImpl = _GetTabImpl(tab);
            if (!tabImpl)
                continue;

            const auto rootPane = tabImpl->GetRootPane();
            if (!rootPane)
                continue;

            const auto foundPane = rootPane->FindPaneBySessionId(sessionId);
            if (!foundPane)
                continue;

            const auto paneId = foundPane->Id();
            if (!paneId)
                co_return false;

            // Bring this window to the foreground. `focus_pane` can target a
            // pane that lives in a *different* window than the one driving the
            // request (e.g. Enter on a session in window B whose pane lives in
            // window A). The `_SetFocusedTab` / `FocusPane` calls below only
            // move XAML focus *within* this window — they don't activate the OS
            // window, and when the target pane is already the focused pane here
            // they no-op entirely. Without an explicit summon the window would
            // then stay in the background whenever it happened to already have
            // the target pane focused, while working only when focus actually
            // transitioned (an accidental side effect). Raising
            // `SummonWindowRequested` mirrors the desktop-notification
            // activation path (TabManagement.cpp) and makes `focus_pane`
            // reliably surface the window regardless of its prior focus state.
            SummonWindowRequested.raise(nullptr, nullptr);

            _SetFocusedTab(tab);
            if (tabImpl->IsZoomed() && tabImpl->GetActivePane() != foundPane)
            {
                _UnZoomIfNeeded();
            }

            // The pane may be a currently-stashed agent pane (Ctrl+Shift+. /
            // openAgentPane toggle). `FindPaneBySessionId` happily returns
            // hidden panes (HidePane only collapses the XAML layout, it
            // doesn't detach from the parent's _firstChild/_secondChild
            // tree), but `FocusPane` → `_Focus()` on a hidden TermControl
            // silently drops because the element isn't in the visual tree.
            // Detect that case and route through `RestoreStashedAgentPane`,
            // which re-adds the pane to the XAML tree and schedules a
            // low-priority Focus() so the freshly re-parented TermControl
            // actually receives focus.
            if (foundPane->IsHidden())
            {
                if (!foundPane->IsAgentPane())
                {
                    tabImpl->ShowPane();
                }
                const auto splitDir = _AgentPanePositionToSplitDirection(
                    tabImpl->EffectiveAgentPanePosition(_settings.GlobalSettings().AgentPanePosition()));
                if (foundPane->IsAgentPane() && tabImpl->RestoreStashedAgentPane(splitDir))
                {
                    // Mirror the unstash to wta so wta's tab.pane_open
                    // state stays in sync. Without this, the
                    // `_SetFocusedTab(tab)` above triggers a `tab_changed`
                    // round-trip whose echo (`agent_state_changed` with
                    // the stale `pane_open=false`) lands in
                    // `OnAgentStateChanged` and immediately re-stashes
                    // the pane we just restored. Matches the unstash
                    // path in `_OpenOrReuseAgentPane`
                    // (TerminalPage.cpp:2510-2518).
                    //
                    // View is intentionally left as nullopt: focus_pane
                    // is a "go look at this session" gesture, not a
                    // chat/sessions view switch, so we let wta echo back
                    // whichever view the pane was last in.
                    _RequestAgentStateForTab(tabImpl, std::nullopt, /*pane_open*/ true);
                    co_return true;
                }
                // Restore precondition failed (e.g. agent pane is the root
                // pane, so there's no parent to fold into). Fall through to
                // the legacy focus path — it will no-op visually but won't
                // crash, and the caller will at least observe a `false`
                // return and can decide to escalate (e.g. open a new pane).
            }

            if (!tabImpl->FocusPane(paneId.value()))
                co_return false;

            if (const auto termControl = foundPane->GetTerminalControl())
            {
                termControl.Focus(winrt::Windows::UI::Xaml::FocusState::Programmatic);
            }
            co_return true;
        }

        co_return false;
    }

}
