// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#pragma once

#include "CommandRunner.h"
#include "ProviderDiagnosticLog.h"
#include "ProviderRegistry.h"

#include <chrono>
#include <functional>
#include <condition_variable>
#include <deque>
#include <mutex>
#include <optional>
#include <thread>
#include <unordered_map>
#include <unordered_set>
#include <vector>

namespace TerminalAppUnitTests
{
    class RichTabProviderTests;
}

namespace Microsoft::Terminal::RichTab::Provider
{
    struct Presentation
    {
        struct TextRange
        {
            size_t start;
            size_t length;

            bool operator==(const TextRange&) const = default;
        };

        struct FieldRange
        {
            std::string field;
            size_t start;
            size_t length;

            bool operator==(const FieldRange&) const = default;
        };

        std::wstring text;
        std::wstring tooltip;
        std::wstring accessibilityText;
        std::vector<TextRange> agentStatusRanges;
        std::string agentStatus;
        std::vector<FieldRange> fieldRanges;

        bool operator==(const Presentation&) const = default;
    };

    struct SessionContext
    {
        std::string sessionId;
        std::filesystem::path workingDirectory;
        bool workingDirectoryAuthoritative{ false };
        std::optional<std::string> shellType;
        std::unordered_map<std::string, std::string> firstPartyFields;
    };

    struct BrokerUpdate
    {
        std::string sessionId;
        uint64_t sessionIncarnation{ 0 };
        uint64_t contextRevision{ 0 };
        uint64_t updateSequence{ 0 };
        std::optional<Presentation> presentation;
        std::vector<std::string> diagnostics;
        uint64_t diagnosticCwdToken{ 0 };
    };

    class ProviderBroker
    {
    public:
        using AttachmentId = uint64_t;
        using Callback = std::function<void(const BrokerUpdate&)>;
        using VisibleFieldMap = std::unordered_map<std::string, std::unordered_set<std::string>>;
        using FieldDisplayNameMap = std::unordered_map<std::string, std::unordered_map<std::string, std::string>>;

        static ProviderBroker& Instance();

        AttachmentId Attach(SessionContext context, Callback callback, VisibleFieldMap visibleFields = {});
        void Detach(AttachmentId attachment);
        void UpdateContext(
            AttachmentId attachment,
            std::filesystem::path workingDirectory,
            bool authoritative,
            std::optional<std::string> shellType);
        void UpdateFirstPartyFields(
            AttachmentId attachment,
            std::unordered_map<std::string, std::string> fields);
        void UpdateAgentWorkingDirectory(
            AttachmentId attachment,
            bool agentActive,
            std::optional<std::string> workingDirectory);
        void TraceCwd(
            std::string_view sessionId,
            AttachmentId attachment,
            CwdDiagnosticStage stage,
            CwdDiagnosticOutcome outcome,
            std::optional<std::filesystem::path> observedPath = std::nullopt,
            uint64_t updateSequence = 0,
            std::optional<uint64_t> outputCwdToken = std::nullopt,
            std::optional<uint64_t> contextRevision = std::nullopt);
        void Activate(AttachmentId attachment);
        void Notify(AttachmentId attachment, ActivationEvent reason);
        void ReloadProviders();
        void SetFieldDisplayNames(
            std::string_view providerId,
            std::unordered_map<std::string, std::string> displayNames);
        void SetVisibleFields(std::string_view providerId, std::vector<std::string> fields);
        void SetVisibleFields(AttachmentId attachment, std::string_view providerId, std::vector<std::string> fields);
        std::optional<std::vector<std::string>> VisibleFields(std::string_view providerId) const;

        uint64_t ProcessEpoch() const noexcept;
        bool GitAvailable() const noexcept;
        bool DiagnosticsEnabled() const noexcept;

        static std::optional<Presentation> ComposePresentation(
            const std::vector<Registration>& providers,
            const std::unordered_map<std::string, Snapshot>& snapshots,
            const VisibleFieldMap& visibleFields = {},
            const FieldDisplayNameMap& fieldDisplayNames = {});
        static std::optional<Presentation> OverlayAgentStatus(
            const std::optional<Presentation>& presentation,
            std::wstring_view text,
            std::string_view status);

    private:
        friend class ::TerminalAppUnitTests::RichTabProviderTests;

        struct PendingRequest
        {
            Request request;
            uint64_t generation{ 0 };
        };

        struct ProviderState
        {
            uint64_t generation{ 0 };
            uint64_t runningGeneration{ 0 };
            bool running{ false };
            std::optional<PendingRequest> pending;
            std::optional<Snapshot> snapshot;
        };

        struct SessionState
        {
            SessionContext context;
            bool agentActive{ false };
            std::optional<std::string> agentWorkingDirectory;
            std::unordered_map<AttachmentId, std::optional<std::string>> activeAgentWorkingDirectories;
            uint64_t sessionIncarnation{ 0 };
            uint64_t contextRevision{ 0 };
            uint64_t updateSequence{ 0 };
            std::optional<std::chrono::steady_clock::time_point> detachedAt;
            std::unordered_map<AttachmentId, Callback> callbacks;
            std::unordered_map<AttachmentId, VisibleFieldMap> visibleFieldsByAttachment;
            std::unordered_map<std::string, ProviderState> providers;
        };

        ProviderBroker();
        explicit ProviderBroker(std::optional<std::filesystem::path> gitBinary);
        ProviderBroker(std::optional<std::filesystem::path> gitBinary, bool enableDiagnosticLogging);
        ~ProviderBroker();

        void _Refresh(
            const std::string& sessionId,
            ActivationEvent reason,
            bool initial,
            std::string_view onlyProvider = {});
        void _RunProvider(
            Registration provider,
            Request request,
            uint64_t generation);
        uint64_t _CwdTokenLocked(const std::filesystem::path& path);
        void _LogCwdLocked(
            const SessionState& session,
            AttachmentId attachment,
            CwdDiagnosticStage stage,
            CwdDiagnosticOutcome outcome,
            std::optional<std::filesystem::path> observedPath = std::nullopt,
            uint64_t updateSequence = 0,
            uint64_t requestId = 0,
            std::optional<uint64_t> outputCwdToken = std::nullopt,
            std::optional<uint64_t> contextRevision = std::nullopt) noexcept;
        void _ProjectHostDirectoryLocked(const SessionState& state, Snapshot& snapshot);
        BrokerUpdate _UpdateFor(
            const std::string& sessionId,
            const SessionState& state,
            std::vector<std::string> diagnostics = {},
            AttachmentId attachment = 0);
        std::vector<std::pair<Callback, BrokerUpdate>> _NotificationsFor(
            const std::string& sessionId,
            const SessionState& state,
            const std::vector<std::string>& diagnostics = {});
        std::vector<std::string> _VisibleFieldsForSession(
            const SessionState& state,
            const Registration& provider,
            std::optional<AttachmentId> onlyAttachment = std::nullopt) const;
        void _Enqueue(std::function<void()> work);
        void _PruneDetachedSessionsLocked();
        void _InvalidateGitStatusWorkingDirectoryLocked(SessionState& session);
        bool _RecomputeAgentWorkingDirectoryLocked(SessionState& session);

        mutable std::mutex _mutex;
        std::mutex _executorMutex;
        std::condition_variable _executorCondition;
        std::deque<std::function<void()>> _executorQueue;
        std::vector<std::thread> _executorWorkers;
        bool _executorStopping{ false };
        CommandRunner _runner;
        const std::optional<std::filesystem::path> _gitBinary;
        // Process-lifetime by design. Production shutdown must never wait for diagnostics.
        ProviderDiagnosticLog* _diagnosticLog{ nullptr };
        std::atomic<bool> _catalogOutcomeLogged{ false };
        std::vector<Registration> _providers;
        VisibleFieldMap _visibleFields;
        FieldDisplayNameMap _fieldDisplayNames;
        std::unordered_map<std::string, SessionState> _sessions;
        std::unordered_map<AttachmentId, std::string> _attachmentSessions;
        uint64_t _processEpoch{ 0 };
        uint64_t _nextSessionIncarnation{ 1 };
        uint64_t _nextAttachment{ 1 };
        uint64_t _nextRequest{ 1 };
        uint64_t _nextCwdToken{ 1 };
        std::unordered_map<std::filesystem::path, uint64_t> _cwdTokens;
        uint64_t _nextGeneration{ 1 };
    };
}
