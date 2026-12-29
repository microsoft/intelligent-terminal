// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#include "precomp.h"

#include "../TerminalProtocol/ProtocolParsing.h"
#include "../TerminalApp/UiDiagnostics.h"
#include "../../tools/wtcli/wtcli_functions.h"
#include "../inc/TerminalProtocolEnvironment.h"

using namespace WEX::TestExecution;
using namespace Microsoft::Terminal::Protocol::Parsing;

namespace TerminalAppUnitTests
{
    class ProtocolParsingTests
    {
        TEST_CLASS(ProtocolParsingTests);

        TEST_METHOD(DefaultPasteRequestUsesDirectRoute);
        TEST_METHOD(UiJournalDistinguishesOwnerAndShutdown);
        TEST_METHOD(UiHistoryFollowsLaunchOrderAcrossRollback);
        TEST_METHOD(CoreHistorySeparatesWindowsAndFiltersStages);
        TEST_METHOD(AgentContextMenuDoesNotBroadcastSelectionRequests);
        TEST_METHOD(AgentAvailabilityUsesDirectRoute);
        TEST_METHOD(AgentInstallationNotifiesPageAndSubscribers);
        TEST_METHOD(AgentSessionsRetiredUsesDirectRoute);
        TEST_METHOD(SessionRegistryChangedUsesDirectRoute);
        TEST_METHOD(RestartRequestIdentityIsStampedOnce);
        TEST_METHOD(BoundedCommandPreservesUtf8Characters);
        TEST_METHOD(BoundedBufferTailAppliesLineAndCharacterLimits);
        TEST_METHOD(BoundedBufferTailPreservesBlankLines);
        TEST_METHOD(CapabilitySupportDistinguishesUnsupportedFromMalformed);
        TEST_METHOD(HookCwdUsesOnlyOwningPaneMetadata);
        TEST_METHOD(AntigravityStopDistinguishesMissingAndFalseIdle);
        TEST_METHOD(HookCwdPreservesProviderWorkspaceAndExecutionSource);
        TEST_METHOD(OversizedOpenCodeHooksRetainTitle);
        TEST_METHOD(OversizedCopilotHooksRetainNotificationType);
        TEST_METHOD(OversizedCopilotHooksRetainTimestamp);
        TEST_METHOD(OversizedOpenCodeBindingRetainsRunningState);
        TEST_METHOD(OversizedCwdChangeRetainsNewDirectory);
        TEST_METHOD(HostClsidOverridesStaleEnvironment);
        TEST_METHOD(UnpublishedStartupRemovesInheritedClsid);
    };

    void ProtocolParsingTests::CoreHistorySeparatesWindowsAndFiltersStages()
    {
        using namespace ::TerminalApp::UiDiagnostics;
        using namespace ::TerminalApp::CoreDiagnostics;
        wchar_t temp[MAX_PATH]{};
        wchar_t file[MAX_PATH]{};
        VERIFY_IS_TRUE(GetTempPathW(MAX_PATH, temp) != 0);
        VERIFY_IS_TRUE(GetTempFileNameW(temp, L"cor", 0, file) != 0);
        auto cleanup = wil::scope_exit([&] { DeleteFileW(file); });
        Journal writer;
        writer.Start(file, {});
        const auto first = writer.OpenPage();
        const auto second = writer.OpenPage();
        VERIFY_ARE_EQUAL(0u, writer.OpenPage());
        ::TerminalApp::Diagnostics::FirstRun fre{};
        fre.phase = decltype(fre.phase)::Settings;
        writer.Checkpoint(first, Capture(fre, {}, {}, 0, false));
        writer.Checkpoint(second, Capture({}, {}, { { true, true, 1, { 1, 45, 74, 0xff, 0x101, 3 } } }, 0, true));
        writer.Shutdown();
        Journal reader;
        reader.Start(file, {});
        const auto state = reader.Read();
        VERIFY_ARE_EQUAL(1u, state.count);
        const auto& core = *state.history[0].core;
        VERIFY_ARE_EQUAL(1u, core.omitted);
        VERIFY_ARE_EQUAL(4u, core.pages[0].phase);
        VERIFY_ARE_EQUAL(2u, core.pages[1].checkpoint);
        const auto& channel = core.pages[1].channels[0];
        VERIFY_ARE_EQUAL(2u, channel.count);
        VERIFY_ARE_EQUAL(3u, channel.missing);
        VERIFY_IS_TRUE(channel.words[1] == 45 && channel.words[2] == 0);
        reader.Shutdown();
    }

    void ProtocolParsingTests::UiJournalDistinguishesOwnerAndShutdown()
    {
        using namespace ::TerminalApp::UiDiagnostics;
        wchar_t temp[MAX_PATH]{};
        wchar_t file[MAX_PATH]{};
        VERIFY_IS_TRUE(GetTempPathW(MAX_PATH, temp) != 0);
        VERIFY_IS_TRUE(GetTempFileNameW(temp, L"uit", 0, file) != 0);
        auto cleanup = wil::scope_exit([&] { DeleteFileW(file); });
        constexpr Version build{ 1, 0, 0, 1 };
        {
            Journal owner;
            owner.Start(file, build);
            VERIFY_IS_TRUE(owner.Read().source == Source::Missing);
            Journal concurrent;
            concurrent.Start(file, build);
            VERIFY_IS_TRUE(concurrent.Read().source == Source::Busy);
            for (int i = 0; i < 16; ++i)
            {
                owner.Observe(Event::MoveForward);
            }
            owner.Observe(Event::SelectionStarted);
        }
        Journal restarted;
        restarted.Start(file, build);
        const auto state = restarted.Read();
        VERIFY_ARE_EQUAL(1u, state.count);
        VERIFY_IS_FALSE(state.history[0].shutdown);
        VERIFY_ARE_EQUAL(1u, state.history[0].trail.dropped);
        VERIFY_IS_TRUE(state.history[0].trail.events.back() == Event::SelectionStarted);
        restarted.Shutdown();
        Journal clean;
        clean.Start(file, build);
        VERIFY_IS_TRUE(clean.Read().history[0].shutdown);
        VERIFY_IS_TRUE(clean.Read().history[0].trail.events.front() == Event{});
        clean.Shutdown();
        wil::unique_hfile broken{ CreateFileW(file, GENERIC_WRITE, 0, nullptr, OPEN_EXISTING, 0, nullptr) };
        DWORD written{};
        VERIFY_IS_TRUE(WriteFile(broken.get(), "bad", 3, &written, nullptr));
        broken.reset();
        Journal damaged;
        damaged.Start(file, build);
        const auto recovered = damaged.Read();
        VERIFY_ARE_EQUAL(3u, recovered.count);
        VERIFY_ARE_EQUAL(1u, recovered.invalidSlots);
        VERIFY_IS_TRUE(recovered.history[2].degraded);
        VERIFY_IS_TRUE(recovered.history[0].shutdown);
        damaged.Shutdown();

        // Truncate the final revision, keeping the complete sibling and older runs.
        broken.reset(CreateFileW(file, GENERIC_WRITE, 0, nullptr, OPEN_EXISTING, 0, nullptr));
        LARGE_INTEGER offset{};
        offset.QuadPart = -12;
        VERIFY_IS_TRUE(SetFilePointerEx(broken.get(), offset, nullptr, FILE_END));
        VERIFY_IS_TRUE(SetEndOfFile(broken.get()));
        broken.reset();
        Journal truncated;
        truncated.Start(file, build);
        const auto partial = truncated.Read();
        VERIFY_ARE_EQUAL(4u, partial.count);
        VERIFY_IS_TRUE(partial.history[0].degraded);
        VERIFY_IS_TRUE(partial.history[1].shutdown);
        truncated.Shutdown();
    }

    void ProtocolParsingTests::UiHistoryFollowsLaunchOrderAcrossRollback()
    {
        using namespace ::TerminalApp::UiDiagnostics;
        wchar_t temp[MAX_PATH]{};
        wchar_t file[MAX_PATH]{};
        VERIFY_IS_TRUE(GetTempPathW(MAX_PATH, temp) != 0);
        VERIFY_IS_TRUE(GetTempFileNameW(temp, L"uit", 0, file) != 0);
        auto cleanup = wil::scope_exit([&] { DeleteFileW(file); });
        const auto now = Journal::Now();
        for (const uint16_t build : std::array<uint16_t, 4>{ 1, 2, 3, 2 })
        {
            Journal writer;
            writer.Start(file, { 1, 0, build, 0 }, now);
            writer.Observe(Event::MoveForward);
            writer.Shutdown();
        }
        {
            Journal next;
            next.Start(file, { 1, 0, 4, 0 }, now);
            const auto state = next.Read(now);
            VERIFY_ARE_EQUAL(3u, state.count);
            VERIFY_ARE_EQUAL(1u, state.omitted);
            VERIFY_ARE_EQUAL(2u, static_cast<unsigned>(state.history[0].version[2]));
            VERIFY_ARE_EQUAL(3u, static_cast<unsigned>(state.history[1].version[2]));
            VERIFY_ARE_EQUAL(2u, static_cast<unsigned>(state.history[2].version[2]));
            VERIFY_ARE_EQUAL(0u, next.Read(now + 7 * 86400).count);
            next.Shutdown();
        }
        for (unsigned i = 0; i < 24; ++i)
        {
            Journal writer;
            writer.Start(file, { 1, 0, 4, 0 }, now + 7 * 86400);
            const auto state = writer.Read(now + 7 * 86400);
            VERIFY_ARE_EQUAL(std::min(i, 20u), state.count);
            VERIFY_ARE_EQUAL(0u, state.invalidSlots);
            writer.Shutdown();
        }
    }

    void ProtocolParsingTests::AntigravityStopDistinguishesMissingAndFalseIdle()
    {
        Json::Value payload;
        payload["conversationId"] = "fixture";
        payload["transcriptPath"] = R"(C:\antigravity-cli\fixture)";
        Json::Value event;
        auto reason = wtcli::HookDrop::Filtered;
        const auto forward = [&]() {
            Json::StreamWriterBuilder writer;
            return wtcli::BuildAgentHookEventJson("agent.stop", "antigravity", Json::writeString(writer, payload), "pane", "", event, &reason);
        };
        VERIFY_IS_FALSE(forward());
        VERIFY_IS_TRUE(reason == wtcli::HookDrop::MissingIdleSignal);
        payload["fullyIdle"] = false;
        VERIFY_IS_FALSE(forward());
        VERIFY_IS_TRUE(reason == wtcli::HookDrop::NotFullyIdle);
        VERIFY_IS_TRUE(event.isNull());
        payload["fullyIdle"] = true;
        VERIFY_IS_TRUE(forward());
        VERIFY_ARE_EQUAL("agent.stop", event["params"]["event"].asString());
    }

    void ProtocolParsingTests::OversizedCopilotHooksRetainNotificationType()
    {
        for (const auto* typeKey : { "notificationType", "notification_type" })
        {
            Json::Value payload;
            payload["sessionId"] = "copilot-session";
            payload[typeKey] = "shell_completed";
            payload["message"] = std::string(wtcli::kMaxHookEventChars, 'x');
            Json::StreamWriterBuilder writer;
            writer["indentation"] = "";
            Json::Value event;
            VERIFY_IS_TRUE(wtcli::BuildAgentHookEventJson("agent.notification", "copilot", Json::writeString(writer, payload), "pane-a", "", event));
            const auto& reduced = event["params"]["payload"];
            VERIFY_IS_TRUE(reduced["_truncated"].asBool());
            VERIFY_ARE_EQUAL("shell_completed", reduced[typeKey].asString());
            VERIFY_IS_TRUE(Json::writeString(writer, event).size() <= wtcli::kMaxHookEventChars);
        }
    }

    void ProtocolParsingTests::OversizedCopilotHooksRetainTimestamp()
    {
        for (const auto* eventType : { "agent.notification", "agent.tool.finished" })
        {
            for (const auto& timestamp : { Json::Value{ Json::UInt64{ 1792473545608 } }, Json::Value{ "2026-10-20T05:19:05.580Z" } })
            {
                Json::Value payload;
                payload["session_id"] = "copilot-session";
                payload["timestamp"] = timestamp;
                payload["message"] = std::string(wtcli::kMaxHookEventChars, 'x');
                Json::StreamWriterBuilder writer;
                writer["indentation"] = "";
                Json::Value event;
                VERIFY_IS_TRUE(wtcli::BuildAgentHookEventJson(eventType, "copilot", Json::writeString(writer, payload), "pane-a", "", event));
                const auto& reduced = event["params"]["payload"];
                VERIFY_IS_TRUE(reduced["_truncated"].asBool());
                VERIFY_ARE_EQUAL(Json::writeString(writer, timestamp), Json::writeString(writer, reduced["timestamp"]));
                VERIFY_IS_TRUE(Json::writeString(writer, event).size() <= wtcli::kMaxHookEventChars);
            }
        }
    }

    void ProtocolParsingTests::OversizedOpenCodeHooksRetainTitle()
    {
        Json::Value payload;
        payload["session_id"] = "opencode-session";
        payload["cwd"] = "C:\\repo";
        payload["pane_owner"] = false;
        const std::string expected(wtcli::kMaxRetainedFieldChars - 1, 'x');
        payload["title"] = expected + "\xE4\xB8\xAD" + std::string(wtcli::kMaxHookEventChars, 'y');
        Json::StreamWriterBuilder writer;
        writer["indentation"] = "";
        const auto input = Json::writeString(writer, payload);
        VERIFY_IS_TRUE(input.size() > wtcli::kMaxHookEventChars);

        Json::Value event;
        VERIFY_IS_TRUE(wtcli::BuildAgentHookEventJson("agent.session.start", "opencode", input, "pane-a", "", event));
        const auto& reduced = event["params"]["payload"];
        VERIFY_IS_TRUE(reduced["_truncated"].asBool());
        VERIFY_ARE_EQUAL(expected, reduced["title"].asString());
        VERIFY_IS_FALSE(reduced["pane_owner"].asBool());
        VERIFY_ARE_EQUAL("opencode-session", event["params"]["agent_session_id"].asString());
        VERIFY_ARE_EQUAL("pane-a", event["params"]["pane_id"].asString());
        VERIFY_IS_TRUE(Json::writeString(writer, event).size() <= wtcli::kMaxHookEventChars);

        payload["title"] = "Small \xE4\xB8\xAD";
        VERIFY_IS_TRUE(wtcli::BuildAgentHookEventJson("agent.session.start", "opencode", Json::writeString(writer, payload), "pane-a", "", event));
        VERIFY_ARE_EQUAL(payload["title"].asString(), event["params"]["payload"]["title"].asString());
        VERIFY_IS_FALSE(event["params"]["payload"]["pane_owner"].asBool());
        VERIFY_IS_FALSE(event["params"]["payload"].isMember("_truncated"));
    }

    void ProtocolParsingTests::OversizedCwdChangeRetainsNewDirectory()
    {
        Json::Value payload;
        payload["session_id"] = "opencode-session";
        payload["cwd"] = "C:\\old";
        payload["new_cwd"] = "D:\\new";
        payload["unrelated"] = std::string(wtcli::kMaxHookEventChars, 'x');
        Json::StreamWriterBuilder writer;
        writer["indentation"] = "";

        Json::Value event;
        VERIFY_IS_TRUE(wtcli::BuildAgentHookEventJson(
            "agent.cwd.changed", "opencode", Json::writeString(writer, payload), "pane-a", "", event));
        const auto& reduced = event["params"]["payload"];
        VERIFY_IS_TRUE(reduced["_truncated"].asBool());
        VERIFY_ARE_EQUAL("C:\\old", reduced["cwd"].asString());
        VERIFY_ARE_EQUAL("D:\\new", reduced["new_cwd"].asString());
        VERIFY_IS_FALSE(reduced.isMember("unrelated"));
        VERIFY_IS_TRUE(Json::writeString(writer, event).size() <= wtcli::kMaxHookEventChars);
    }

    void ProtocolParsingTests::OversizedOpenCodeBindingRetainsRunningState()
    {
        Json::Value payload;
        payload["session_id"] = "opencode-session";
        payload["cwd"] = "C:\\repo";
        payload["title"] = std::string(wtcli::kMaxHookEventChars, 'x');
        Json::StreamWriterBuilder writer;
        writer["indentation"] = "";

        for (const bool running : { false, true })
        {
            payload["running"] = running;
            Json::Value event;
            VERIFY_IS_TRUE(wtcli::BuildAgentHookEventJson(
                "agent.session.start", "opencode", Json::writeString(writer, payload), "pane-a", "", event));
            const auto& reduced = event["params"]["payload"];
            VERIFY_IS_TRUE(reduced["_truncated"].asBool());
            VERIFY_IS_TRUE(reduced["running"].isBool());
            VERIFY_ARE_EQUAL(running, reduced["running"].asBool());
            VERIFY_IS_TRUE(Json::writeString(writer, event).size() <= wtcli::kMaxHookEventChars);
        }
    }

    void ProtocolParsingTests::UnpublishedStartupRemovesInheritedClsid()
    {
        const auto original = wil::TryGetEnvironmentVariableW<std::wstring>(L"WT_COM_CLSID");
        const auto restore = wil::scope_exit([&]() noexcept {
            LOG_IF_WIN32_BOOL_FALSE(SetEnvironmentVariableW(L"WT_COM_CLSID", original.empty() ? nullptr : original.c_str()));
        });
        VERIFY_WIN32_BOOL_SUCCEEDED(SetEnvironmentVariableW(L"WT_COM_CLSID", L"{parent-host}"));

        const auto snapshot = Microsoft::Terminal::Protocol::CaptureProtocolStartupEnvironment();
        til::env captured{ snapshot.get() };
        VERIFY_ARE_EQUAL(size_t{ 0 }, captured.as_map().count(L"WT_COM_CLSID"));
        // No local server is published: the same state as failed registration.
        const auto host = wil::TryGetEnvironmentVariableW<std::wstring>(L"WT_COM_CLSID");
        VERIFY_IS_TRUE(host.empty());
        til::env child;
        child.as_map().insert_or_assign(L"WT_COM_CLSID", L"{stale-profile}");
        Microsoft::Terminal::Protocol::ApplyHostClsid(child, host);
        VERIFY_ARE_EQUAL(size_t{ 0 }, child.as_map().count(L"WT_COM_CLSID"));

        VERIFY_WIN32_BOOL_SUCCEEDED(SetEnvironmentVariableW(L"WT_COM_CLSID", L"{local-host}"));
        Microsoft::Terminal::Protocol::ApplyHostClsid(child, wil::TryGetEnvironmentVariableW<std::wstring>(L"WT_COM_CLSID"));
        VERIFY_ARE_EQUAL(L"{local-host}", child.as_map().at(L"WT_COM_CLSID"));
    }

    void ProtocolParsingTests::HostClsidOverridesStaleEnvironment()
    {
        til::env environment;
        environment.as_map().insert_or_assign(L"PATH", L"preserved");
        for (const auto* host : { L"", L"{current-host}", L"", L"{restarted-host}" })
        {
            environment.as_map().insert_or_assign(L"wT_cOm_ClSiD", L"{stale-profile-or-snapshot}");
            Microsoft::Terminal::Protocol::ApplyHostClsid(environment, host);
            VERIFY_ARE_EQUAL(L"preserved", environment.as_map().at(L"PATH"));
            if (*host)
            {
                VERIFY_ARE_EQUAL(host, environment.as_map().at(L"WT_COM_CLSID"));
                VERIFY_ARE_EQUAL(size_t{ 2 }, environment.as_map().size());
            }
            else
            {
                VERIFY_ARE_EQUAL(size_t{ 0 }, environment.as_map().count(L"WT_COM_CLSID"));
                VERIFY_ARE_EQUAL(size_t{ 1 }, environment.as_map().size());
            }
        }
    }

    void ProtocolParsingTests::CapabilitySupportDistinguishesUnsupportedFromMalformed()
    {
        for (const auto* payload : { R"(["get_pane_context"])", R"(["other","get_pane_context"])" })
        {
            Json::Value capabilities;
            VERIFY_IS_TRUE(ParseJson(payload, capabilities));
            VERIFY_ARE_EQUAL(CapabilitySupport::Supported, ClassifyCapability(capabilities, "get_pane_context"));
        }
        for (const auto* payload : { "[]", R"(["other"])" })
        {
            Json::Value capabilities;
            VERIFY_IS_TRUE(ParseJson(payload, capabilities));
            VERIFY_ARE_EQUAL(CapabilitySupport::Unsupported, ClassifyCapability(capabilities, "get_pane_context"));
        }
        for (const auto* payload : { "null", "{}", "true", "1", R"("get_pane_context")", "[null]", R"(["get_pane_context",{}])", R"([false,"get_pane_context"])" })
        {
            Json::Value capabilities;
            VERIFY_IS_TRUE(ParseJson(payload, capabilities));
            VERIFY_ARE_EQUAL(CapabilitySupport::Invalid, ClassifyCapability(capabilities, "get_pane_context"));
        }
    }

    void ProtocolParsingTests::DefaultPasteRequestUsesDirectRoute()
    {
        Json::Value event;
        const auto route = ClassifySendEvent(
            R"({"type":"event","method":"request_default_paste","params":{"window_id":"1","tab_id":"tab-a","pane_id":"pane-a"}})",
            event);

        VERIFY_ARE_EQUAL(SendEventRoute::DefaultPaste, route);
        VERIFY_ARE_EQUAL("request_default_paste", event["method"].asString());
    }

    void ProtocolParsingTests::AgentContextMenuDoesNotBroadcastSelectionRequests()
    {
        Json::Value event;
        const auto route = ClassifySendEvent(
            R"({"type":"event","method":"agent_context_menu","params":{"action":"show","window_id":"1","tab_id":"tab-a","pane_id":"pane-a","epoch":"helper-a","sequence":1,"token":"selection-a","has_selection":true}})",
            event);
        VERIFY_ARE_EQUAL(SendEventRoute::AgentContextMenu, route);
        VERIFY_ARE_EQUAL("show", event["params"]["action"].asString());
    }

    void ProtocolParsingTests::AgentAvailabilityUsesDirectRoute()
    {
        Json::Value event;
        const auto route = ClassifySendEvent(
            R"({"type":"event","method":"agent_availability_changed","params":{"agent_id":"copilot","tab_id":"tab-a"}})",
            event);

        VERIFY_ARE_EQUAL(SendEventRoute::AgentAvailability, route);
        VERIFY_ARE_EQUAL("copilot", event["params"]["agent_id"].asString());
    }

    void ProtocolParsingTests::AgentSessionsRetiredUsesDirectRoute()
    {
        Json::Value event;
        const auto route = ClassifySendEvent(
            R"({"type":"event","method":"agent_sessions_retired","params":{"operation_id":"123-1","success":true,"reason":"restart_agent_stack","failed_tabs":[]}})",
            event);

        VERIFY_ARE_EQUAL(SendEventRoute::AgentSessionsRetired, route);
        VERIFY_ARE_EQUAL("123-1", event["params"]["operation_id"].asString());
    }

    void ProtocolParsingTests::AgentInstallationNotifiesPageAndSubscribers()
    {
        Json::Value event;
        VERIFY_ARE_EQUAL(
            SendEventRoute::AgentInstallation,
            ClassifySendEvent(
                R"({"type":"event","method":"agent_availability_changed","params":{"agent_id":"copilot","tab_id":"tab-a","installation_completed":true}})",
                event));
        VERIFY_ARE_EQUAL("agent_availability_changed", event["method"].asString());
        VERIFY_ARE_EQUAL("copilot", event["params"]["agent_id"].asString());
        VERIFY_ARE_EQUAL("tab-a", event["params"]["tab_id"].asString());

        for (const auto* payload : {
                 R"({"method":"agent_availability_changed","params":{"installation_completed":false}})",
                 R"({"method":"agent_availability_changed","params":{"installation_completed":"true"}})",
                 R"({"method":"agent_availability_changed","params":null})",
                 R"({"method":"agent_availability_changed"})" })
        {
            VERIFY_ARE_EQUAL(SendEventRoute::AgentAvailability, ClassifySendEvent(payload, event));
        }
    }

    void ProtocolParsingTests::SessionRegistryChangedUsesDirectRoute()
    {
        Json::Value event;
        const auto route = ClassifySendEvent(
            R"({"type":"event","method":"session_registry_changed","params":{"session_id":"session-a","pane_session_id":"pane-a","status":"Attention"}})",
            event);

        VERIFY_ARE_EQUAL(SendEventRoute::SessionRegistryChanged, route);
        VERIFY_ARE_EQUAL("session-a", event["params"]["session_id"].asString());
        VERIFY_ARE_EQUAL("pane-a", event["params"]["pane_session_id"].asString());
        VERIFY_ARE_EQUAL("Attention", event["params"]["status"].asString());
    }

    void ProtocolParsingTests::RestartRequestIdentityIsStampedOnce()
    {
        Json::Value event;
        VERIFY_IS_TRUE(ParseJson(
            R"({"type":"event","method":"restart_agent_stack","params":{}})",
            event));

        EnsureRequestId(event, "request-1");
        EnsureRequestId(event, "request-2");

        VERIFY_ARE_EQUAL("request-1", event["params"]["request_id"].asString());
    }

    void ProtocolParsingTests::BoundedCommandPreservesUtf8Characters()
    {
        const auto result = BuildBoundedCommand("a\xF0\x9F\x8D\xA6"
                                                "bc",
                                                1,
                                                3);
        VERIFY_ARE_EQUAL(std::string{ "a\xF0\x9F\x8D\xA6"
                                     "b" },
                         result.content);
        VERIFY_ARE_EQUAL(1, result.lineCount);
        VERIFY_IS_TRUE(result.truncated);

        const auto lines = BuildBoundedCommand("command\r\n"
                                               "first\r\n"
                                               "second\r\n",
                                               2,
                                               100);
        VERIFY_ARE_EQUAL("command\n"
                         "first",
                         lines.content);
        VERIFY_ARE_EQUAL(2, lines.lineCount);
        VERIFY_IS_TRUE(lines.truncated);

        const auto newlineLookahead = BuildBoundedCommand("command\n", 2, 7);
        VERIFY_ARE_EQUAL("command", newlineLookahead.content);
        VERIFY_IS_TRUE(newlineLookahead.truncated);

        const auto blankLineLookahead = BuildBoundedCommand("command\n\n", 2, 100);
        VERIFY_ARE_EQUAL("command\n", blankLineLookahead.content);
        VERIFY_ARE_EQUAL(2, blankLineLookahead.lineCount);
        VERIFY_IS_TRUE(blankLineLookahead.truncated);

        const auto leadingBlankLines = BuildBoundedCommand("\n\n"
                                                           "command\n",
                                                           10,
                                                           100);
        VERIFY_ARE_EQUAL("\n\n"
                         "command\n",
                         leadingBlankLines.content);
        VERIFY_ARE_EQUAL(4, leadingBlankLines.lineCount);
        VERIFY_IS_FALSE(leadingBlankLines.truncated);
    }

    void ProtocolParsingTests::BoundedBufferTailAppliesLineAndCharacterLimits()
    {
        const auto byLines = BuildBoundedBufferTail("first\r\n"
                                                  "second\r\n"
                                                  "third\r\n",
                                                  2,
                                                  100);
        VERIFY_ARE_EQUAL("second\n"
                         "third",
                         byLines.content);
        VERIFY_ARE_EQUAL(2, byLines.lineCount);
        VERIFY_IS_TRUE(byLines.truncated);

        const auto byCharacters = BuildBoundedBufferTail("one\r\n"
                                                       "two\r\n"
                                                       "three\r\n",
                                                       3,
                                                       6);
        VERIFY_ARE_EQUAL("\n"
                         "three",
                         byCharacters.content);
        VERIFY_ARE_EQUAL(2, byCharacters.lineCount);
        VERIFY_IS_TRUE(byCharacters.truncated);

        const auto exact = BuildBoundedBufferTail("one\r\n"
                                                 "two\r\n",
                                                 2,
                                                 7);
        VERIFY_ARE_EQUAL("one\n"
                         "two",
                         exact.content);
        VERIFY_ARE_EQUAL(2, exact.lineCount);
        VERIFY_IS_FALSE(exact.truncated);
    }

    void ProtocolParsingTests::BoundedBufferTailPreservesBlankLines()
    {
        const auto leading = BuildBoundedBufferTail("\r\n\r\n"
                                                   "error\r\n",
                                                   3,
                                                   100);
        VERIFY_ARE_EQUAL("\n\n"
                         "error",
                         leading.content);
        VERIFY_ARE_EQUAL(3, leading.lineCount);
        VERIFY_IS_FALSE(leading.truncated);

        const auto selectedTail = BuildBoundedBufferTail("older\r\n\r\n\r\n"
                                                        "error\r\n",
                                                        3,
                                                        100);
        VERIFY_ARE_EQUAL("\n\n"
                         "error",
                         selectedTail.content);
        VERIFY_ARE_EQUAL(3, selectedTail.lineCount);
        VERIFY_IS_TRUE(selectedTail.truncated);

        const auto interior = BuildBoundedBufferTail("first\r\n\r\n"
                                                    "error\r\n",
                                                    3,
                                                    100);
        VERIFY_ARE_EQUAL("first\n\n"
                         "error",
                         interior.content);
        VERIFY_ARE_EQUAL(3, interior.lineCount);
        VERIFY_IS_FALSE(interior.truncated);

        const auto trailing = BuildBoundedBufferTail("error\r\n\r\n", 3, 100);
        VERIFY_ARE_EQUAL("error\n", trailing.content);
        VERIFY_ARE_EQUAL(2, trailing.lineCount);
        VERIFY_IS_FALSE(trailing.truncated);

        const auto terminated = BuildBoundedBufferTail("error\r\n", 3, 100);
        VERIFY_ARE_EQUAL("error", terminated.content);
        VERIFY_ARE_EQUAL(1, terminated.lineCount);
        VERIFY_IS_FALSE(terminated.truncated);
    }

    void ProtocolParsingTests::HookCwdUsesOnlyOwningPaneMetadata()
    {
        Json::Value event;
        VERIFY_IS_TRUE(wtcli::BuildAgentHookEventJson(
            "agent.prompt.submit", "antigravity", R"({"conversationId":"cwd-regression","workspacePaths":[],"transcriptPath":"/fixture/antigravity-cli/transcript.jsonl","artifactDirectoryPath":"private-provider-metadata"})", "owning-pane", "", event));
        Json::Value pane;
        pane["cwd"] = "C:\\cli-workspace";
        pane["title"] = "private-pane-metadata";
        wtcli::ApplyAgentHookPaneCwd(event["params"]["payload"], pane, false);
        VERIFY_ARE_EQUAL("C:\\cli-workspace", event["params"]["payload"]["cwd"].asString());
        VERIFY_ARE_EQUAL("cwd-regression", event["params"]["agent_session_id"].asString());
        VERIFY_ARE_EQUAL("owning-pane", event["params"]["pane_id"].asString());
        Json::StreamWriterBuilder writer;
        const auto serialized = Json::writeString(writer, event);
        VERIFY_ARE_EQUAL(std::string::npos, serialized.find("private-provider-metadata"));
        VERIFY_ARE_EQUAL(std::string::npos, serialized.find("private-pane-metadata"));
    }

    void ProtocolParsingTests::HookCwdPreservesProviderWorkspaceAndExecutionSource()
    {
        Json::Value payload{ Json::objectValue };
        Json::Value pane;
        pane["cwd"] = "/cli-workspace";
        wtcli::ApplyAgentHookPaneCwd(payload, pane, true);
        VERIFY_ARE_EQUAL("/cli-workspace", payload["cwd"].asString());

        payload["cwd"] = "/provider-workspace";
        wtcli::ApplyAgentHookPaneCwd(payload, pane, true);
        VERIFY_ARE_EQUAL("/provider-workspace", payload["cwd"].asString());

        payload = Json::Value{ Json::objectValue };
        pane["cwd"] = "C:\\windows-launcher";
        wtcli::ApplyAgentHookPaneCwd(payload, pane, true);
        VERIFY_IS_FALSE(payload.isMember("cwd"));
        pane["cwd"] = "/linux-workspace";
        wtcli::ApplyAgentHookPaneCwd(payload, pane, false);
        VERIFY_IS_FALSE(payload.isMember("cwd"));
        for (const auto cwd : { Json::Value{}, Json::Value{ 42 }, Json::Value{ "" }, Json::Value{ "relative" } })
        {
            pane["cwd"] = cwd;
            wtcli::ApplyAgentHookPaneCwd(payload, pane, false);
            wtcli::ApplyAgentHookPaneCwd(payload, pane, true);
            VERIFY_IS_FALSE(payload.isMember("cwd"));
        }
        for (const auto cwd : { "C:/cli-workspace", "\\\\server\\share\\cli-workspace" })
        {
            payload = Json::Value{ Json::objectValue };
            pane["cwd"] = cwd;
            wtcli::ApplyAgentHookPaneCwd(payload, pane, false);
            VERIFY_ARE_EQUAL(std::string{ cwd }, payload["cwd"].asString());
        }
    }
}
