// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#include "ProviderBroker.h"
#include "BuiltInProviderCatalog.h"

#include <windows.h>
#include <bcrypt.h>

#include <algorithm>
#include <array>
#include <charconv>
#include <cwctype>
#include <iterator>
#include <stdexcept>
#include <thread>

namespace Microsoft::Terminal::RichTab::Provider
{
    namespace
    {
        constexpr auto ProviderTimeout = std::chrono::seconds{ 5 };
        constexpr auto DetachedSessionRetention = std::chrono::seconds{ 30 };

        bool _IsBuiltInGitStatus(const Registration& provider)
        {
            return provider.manifest.id == "com.microsoft.intelligent-terminal.git-status" &&
                   provider.origin == RegistrationOrigin::BuiltInCatalog &&
                   provider.kind == RegistrationKind::Managed &&
                   provider.enabled && provider.integrityValid &&
                   provider.root == BuiltInProviderCatalog::PackageRoot() / L"RichTabProviders" / L"GitStatus";
        }

        bool _OnlyHostFields(const std::vector<std::string>& fields) noexcept
        {
            // Unknown future fields still need the provider.
            return std::ranges::all_of(fields, [](const auto& id) {
                return id == "agentStatus" || id == "workingDirectory";
            });
        }

        bool _SkipExecution(const std::vector<std::string>& fields, const bool builtInGitStatus) noexcept
        {
            return fields.empty() || (builtInGitStatus && _OnlyHostFields(fields));
        }

        bool _IsDiagnosticEligible(const Registration& provider) noexcept
        {
            return provider.origin == RegistrationOrigin::BuiltInCatalog &&
                   provider.manifest.id == "com.microsoft.intelligent-terminal.git-status";
        }

        uint8_t _FieldMask(const std::vector<std::string>& fields) noexcept
        {
            uint8_t result = ProviderFieldNone;
            for (const auto& field : fields)
            {
                if (field == "agentStatus")
                {
                    result |= ProviderFieldAgentStatus;
                }
                else if (field == "workingDirectory")
                {
                    result |= ProviderFieldWorkingDirectory;
                }
                else if (field == "repository")
                {
                    result |= ProviderFieldRepository;
                }
                else if (field == "branch")
                {
                    result |= ProviderFieldBranch;
                }
                else if (field == "changes")
                {
                    result |= ProviderFieldChanges;
                }
            }
            return result;
        }

        uint8_t _FieldMask(const Snapshot& snapshot) noexcept
        {
            uint8_t result = ProviderFieldNone;
            for (const auto& [field, _] : snapshot.fields)
            {
                if (field == "agentStatus")
                {
                    result |= ProviderFieldAgentStatus;
                }
                else if (field == "workingDirectory")
                {
                    result |= ProviderFieldWorkingDirectory;
                }
                else if (field == "repository")
                {
                    result |= ProviderFieldRepository;
                }
                else if (field == "branch")
                {
                    result |= ProviderFieldBranch;
                }
                else if (field == "changes")
                {
                    result |= ProviderFieldChanges;
                }
            }
            return result;
        }

        void _ClearGitStatusCwdDependentFields(Snapshot& snapshot)
        {
            for (const auto* field : { "workingDirectory", "repository", "branch", "changes" })
            {
                snapshot.fields.erase(field);
            }
            snapshot.tooltip.reset();
        }

        bool _Handles(const Manifest& manifest, const ActivationEvent event)
        {
            return std::find(
                       manifest.activationEvents.begin(),
                       manifest.activationEvents.end(),
                       event) != manifest.activationEvents.end();
        }

        std::wstring _ToWide(const std::string_view value)
        {
            if (value.empty())
            {
                return {};
            }
            const auto required = MultiByteToWideChar(
                CP_UTF8,
                MB_ERR_INVALID_CHARS,
                value.data(),
                static_cast<int>(value.size()),
                nullptr,
                0);
            if (required <= 0)
            {
                return {};
            }
            std::wstring result(static_cast<size_t>(required), L'\0');
            if (MultiByteToWideChar(
                    CP_UTF8,
                    MB_ERR_INVALID_CHARS,
                    value.data(),
                    static_cast<int>(value.size()),
                    result.data(),
                    required) != required)
            {
                return {};
            }
            return result;
        }

        std::wstring _ValueText(const FieldValue& value)
        {
            return std::visit(
                [](const auto& current) -> std::wstring {
                    using T = std::decay_t<decltype(current)>;
                    if constexpr (std::is_same_v<T, std::string>)
                    {
                        return _ToWide(current);
                    }
                    else if constexpr (std::is_same_v<T, bool>)
                    {
                        return current ? L"true" : L"false";
                    }
                    else
                    {
                        return std::to_wstring(current);
                    }
                },
                value);
        }

        void _Append(std::wstring& target, const std::wstring_view value, const std::wstring_view separator)
        {
            if (value.empty())
            {
                return;
            }
            if (!target.empty())
            {
                target.append(separator);
            }
            target.append(value);
        }
    }

    ProviderBroker& ProviderBroker::Instance()
    {
        static ProviderBroker instance;
        return instance;
    }

    ProviderBroker::ProviderBroker() :
        ProviderBroker{ CommandRunner::ResolveGit(), true }
    {
    }

    ProviderBroker::ProviderBroker(std::optional<std::filesystem::path> gitBinary) :
        ProviderBroker{ std::move(gitBinary), false }
    {
    }

    ProviderBroker::ProviderBroker(
        std::optional<std::filesystem::path> gitBinary,
        const bool enableDiagnosticLogging) :
        _gitBinary{ std::move(gitBinary) }
    {
        if (BCryptGenRandom(
                nullptr,
                reinterpret_cast<PUCHAR>(&_processEpoch),
                sizeof(_processEpoch),
                BCRYPT_USE_SYSTEM_PREFERRED_RNG) < 0 ||
            _processEpoch == 0)
        {
            _processEpoch = (GetTickCount64() << 16) ^ GetCurrentProcessId();
        }
        if (enableDiagnosticLogging)
        {
            _diagnosticLog = ProviderDiagnosticLog::Create(_processEpoch);
        }
        constexpr size_t WorkerCount{ 4 };
        _executorWorkers.reserve(WorkerCount);
        for (size_t index = 0; index < WorkerCount; ++index)
        {
            _executorWorkers.emplace_back([this]() {
                for (;;)
                {
                    std::function<void()> work;
                    {
                        std::unique_lock lock{ _executorMutex };
                        _executorCondition.wait(lock, [&]() {
                            return _executorStopping || !_executorQueue.empty();
                        });
                        if (_executorStopping)
                        {
                            return;
                        }
                        work = std::move(_executorQueue.front());
                        _executorQueue.pop_front();
                    }
                    work();
                }
            });
        }
        ReloadProviders();
    }

    ProviderBroker::~ProviderBroker()
    {
        {
            std::lock_guard lock{ _executorMutex };
            _executorStopping = true;
            _executorQueue.clear();
        }
        _executorCondition.notify_all();
        for (auto& worker : _executorWorkers)
        {
            if (worker.joinable())
            {
                worker.join();
            }
        }
    }

    void ProviderBroker::_Enqueue(std::function<void()> work)
    {
        {
            std::lock_guard lock{ _executorMutex };
            if (_executorStopping)
            {
                return;
            }
            _executorQueue.emplace_back(std::move(work));
        }
        _executorCondition.notify_one();
    }

    uint64_t ProviderBroker::ProcessEpoch() const noexcept
    {
        return _processEpoch;
    }

    bool ProviderBroker::GitAvailable() const noexcept
    {
        return _gitBinary.has_value();
    }

    void ProviderBroker::ReloadProviders()
    {
        auto builtIns = BuiltInProviderCatalog::Load(BuiltInProviderCatalog::PackageRoot());
        if (_diagnosticLog && !_catalogOutcomeLogged.exchange(true, std::memory_order_acq_rel))
        {
            ProviderDiagnosticRecord record;
            record.event = ProviderDiagnosticEvent::Catalog;
            record.timestamp = ProviderDiagnosticTimestamp();
            record.processId = GetCurrentProcessId();
            record.processEpoch = _processEpoch;
            record.catalogOutcome = builtIns.outcome;
            if (builtIns.value && !builtIns.value->empty())
            {
                const auto& provider = builtIns.value->front();
                record.catalogOrigin = provider.origin == RegistrationOrigin::BuiltInCatalog;
                record.providerVersion = ParseProviderDiagnosticVersion(provider.manifest.version);
            }
            _diagnosticLog->TryLog(record);
        }
        std::vector<Registration> providers;
        if (builtIns.value)
        {
            providers = std::move(*builtIns.value);
        }
        std::sort(providers.begin(), providers.end(), [](const auto& first, const auto& second) {
            return first.manifest.id < second.manifest.id;
        });

        std::vector<std::pair<Callback, BrokerUpdate>> notifications;
        {
            std::lock_guard lock{ _mutex };
            _providers = std::move(providers);
            for (auto& [sessionId, session] : _sessions)
            {
                std::erase_if(session.providers, [&](const auto& item) {
                    return std::none_of(_providers.begin(), _providers.end(), [&](const auto& provider) {
                        return provider.manifest.id == item.first;
                    });
                });
                for (auto& [_, provider] : session.providers)
                {
                    provider.generation = _nextGeneration++;
                    provider.pending.reset();
                    provider.snapshot.reset();
                }

                ++session.updateSequence;
                auto updates = _NotificationsFor(sessionId, session);
                notifications.insert(notifications.end(), std::make_move_iterator(updates.begin()), std::make_move_iterator(updates.end()));
            }
        }

        for (const auto& [callback, update] : notifications)
        {
            callback(update);
        }
    }

    void ProviderBroker::SetVisibleFields(std::string_view providerId, std::vector<std::string> fields)
    {
        std::vector<std::pair<Callback, BrokerUpdate>> notifications;
        std::vector<std::string> sessionIdsToRefresh;
        {
            std::lock_guard lock{ _mutex };
            const auto provider = std::find_if(_providers.begin(), _providers.end(), [&](const auto& candidate) {
                return candidate.manifest.id == providerId;
            });
            if (provider == _providers.end())
            {
                return;
            }

            std::unordered_set<std::string> declaredFields;
            declaredFields.reserve(provider->manifest.fields.size());
            for (const auto& field : provider->manifest.fields)
            {
                declaredFields.emplace(field.id);
            }

            std::unordered_set<std::string> selectedFields;
            selectedFields.reserve(fields.size());
            for (auto& field : fields)
            {
                if (declaredFields.contains(field))
                {
                    selectedFields.emplace(std::move(field));
                }
            }

            const auto current = _visibleFields.find(provider->manifest.id);
            if (current != _visibleFields.end() && current->second == selectedFields)
            {
                return;
            }

            _visibleFields.insert_or_assign(provider->manifest.id, std::move(selectedFields));
            const auto builtInGitStatus = _IsBuiltInGitStatus(*provider);

            for (auto& [sessionId, session] : _sessions)
            {
                if (!session.callbacks.empty())
                {
                    sessionIdsToRefresh.push_back(sessionId);
                }
                if (_SkipExecution(_VisibleFieldsForSession(session, *provider), builtInGitStatus))
                {
                    if (const auto state = session.providers.find(provider->manifest.id); state != session.providers.end())
                    {
                        state->second.generation = _nextGeneration++;
                        state->second.pending.reset();
                        state->second.snapshot.reset();
                    }
                }
                ++session.updateSequence;
                auto updates = _NotificationsFor(sessionId, session);
                notifications.insert(notifications.end(), std::make_move_iterator(updates.begin()), std::make_move_iterator(updates.end()));
            }
        }

        for (const auto& [callback, update] : notifications)
        {
            callback(update);
        }

        for (const auto& sid : sessionIdsToRefresh)
        {
            _Refresh(sid, ActivationEvent::ManualRefresh, false);
        }
    }

    void ProviderBroker::SetVisibleFields(
        const AttachmentId attachment,
        const std::string_view providerId,
        std::vector<std::string> fields)
    {
        std::vector<std::pair<Callback, BrokerUpdate>> notifications;
        std::string sessionId;
        {
            std::lock_guard lock{ _mutex };
            const auto attached = _attachmentSessions.find(attachment);
            const auto provider = std::find_if(_providers.begin(), _providers.end(), [&](const auto& candidate) {
                return candidate.manifest.id == providerId;
            });
            if (attached == _attachmentSessions.end() || provider == _providers.end())
            {
                return;
            }

            std::unordered_set<std::string> selectedFields;
            for (auto& field : fields)
            {
                if (std::any_of(provider->manifest.fields.begin(), provider->manifest.fields.end(), [&](const auto& declared) {
                        return declared.id == field;
                    }))
                {
                    selectedFields.emplace(std::move(field));
                }
            }

            sessionId = attached->second;
            auto& session = _sessions.at(sessionId);
            auto& ownerFields = session.visibleFieldsByAttachment[attachment];
            const auto previous = ownerFields.find(provider->manifest.id);
            if (previous != ownerFields.end() && previous->second == selectedFields)
            {
                return;
            }
            ownerFields.insert_or_assign(provider->manifest.id, std::move(selectedFields));
            if (_SkipExecution(_VisibleFieldsForSession(session, *provider), _IsBuiltInGitStatus(*provider)))
            {
                if (const auto state = session.providers.find(provider->manifest.id); state != session.providers.end())
                {
                    state->second.generation = _nextGeneration++;
                    state->second.pending.reset();
                    state->second.snapshot.reset();
                }
            }
            ++session.updateSequence;
            notifications = _NotificationsFor(sessionId, session);
        }
        for (const auto& [callback, update] : notifications)
        {
            callback(update);
        }
        _Refresh(sessionId, ActivationEvent::ManualRefresh, false);
    }

    void ProviderBroker::SetFieldDisplayNames(
        std::string_view providerId,
        std::unordered_map<std::string, std::string> displayNames)
    {
        std::vector<std::pair<Callback, BrokerUpdate>> notifications;
        {
            std::lock_guard lock{ _mutex };
            const auto provider = std::find_if(_providers.begin(), _providers.end(), [&](const auto& candidate) {
                return candidate.manifest.id == providerId;
            });
            if (provider == _providers.end())
            {
                return;
            }

            std::unordered_set<std::string> declaredFields;
            declaredFields.reserve(provider->manifest.fields.size());
            for (const auto& field : provider->manifest.fields)
            {
                declaredFields.emplace(field.id);
            }

            std::unordered_map<std::string, std::string> localizedDisplayNames;
            localizedDisplayNames.reserve(displayNames.size());
            for (auto& [field, displayName] : displayNames)
            {
                if (declaredFields.contains(field) && !displayName.empty())
                {
                    localizedDisplayNames.emplace(std::move(field), std::move(displayName));
                }
            }

            const auto current = _fieldDisplayNames.find(provider->manifest.id);
            if (current != _fieldDisplayNames.end() && current->second == localizedDisplayNames)
            {
                return;
            }
            _fieldDisplayNames.insert_or_assign(provider->manifest.id, std::move(localizedDisplayNames));

            for (auto& [sessionId, session] : _sessions)
            {
                ++session.updateSequence;
                auto updates = _NotificationsFor(sessionId, session);
                notifications.insert(notifications.end(), std::make_move_iterator(updates.begin()), std::make_move_iterator(updates.end()));
            }
        }

        for (const auto& [callback, update] : notifications)
        {
            callback(update);
        }
    }

    std::optional<std::vector<std::string>> ProviderBroker::VisibleFields(std::string_view providerId) const
    {
        std::lock_guard lock{ _mutex };
        const auto provider = std::find_if(_providers.begin(), _providers.end(), [&](const auto& candidate) {
            return candidate.manifest.id == providerId;
        });
        if (provider == _providers.end())
        {
            return std::nullopt;
        }

        const auto selected = _visibleFields.find(provider->manifest.id);
        std::vector<std::string> result;
        result.reserve(provider->manifest.fields.size());
        for (const auto& field : provider->manifest.fields)
        {
            if (selected != _visibleFields.end() ? selected->second.contains(field.id) : field.defaultVisible)
            {
                result.emplace_back(field.id);
            }
        }
        return result;
    }

    ProviderBroker::AttachmentId ProviderBroker::Attach(SessionContext context, Callback callback, VisibleFieldMap visibleFields)
    {
        if (context.sessionId.empty())
        {
            return 0;
        }

        AttachmentId attachment = 0;
        std::optional<BrokerUpdate> existing;
        bool contextChanged = false;
        auto initialCallback = callback;
        std::vector<std::pair<Callback, BrokerUpdate>> previousCallbacks;
        {
            std::lock_guard lock{ _mutex };
            _PruneDetachedSessionsLocked();
            attachment = _nextAttachment++;
            auto& session = _sessions[context.sessionId];
            session.detachedAt.reset();
            if (session.context.sessionId.empty())
            {
                session.context = context;
                session.sessionIncarnation = _nextSessionIncarnation++;
            }
            else if (
                session.context.workingDirectory != context.workingDirectory ||
                session.context.workingDirectoryAuthoritative != context.workingDirectoryAuthoritative ||
                session.context.shellType != context.shellType)
            {
                contextChanged = true;
                session.context.workingDirectory = std::move(context.workingDirectory);
                session.context.workingDirectoryAuthoritative = context.workingDirectoryAuthoritative;
                session.context.shellType = std::move(context.shellType);
                ++session.contextRevision;
                for (auto& [_, provider] : session.providers)
                {
                    provider.generation = _nextGeneration++;
                    provider.pending.reset();
                }
                _InvalidateGitStatusWorkingDirectoryLocked(session);
                ++session.updateSequence;
            }
            session.callbacks.emplace(attachment, std::move(callback));
            if (!visibleFields.empty())
            {
                session.visibleFieldsByAttachment.emplace(attachment, std::move(visibleFields));
            }
            _attachmentSessions.emplace(attachment, session.context.sessionId);
            // A second attachment can change the shell directory. Host-only
            // fields have no later provider completion to notify existing views.
            if (_RecomputeAgentWorkingDirectoryLocked(session) || contextChanged)
            {
                for (const auto& [id, listener] : session.callbacks)
                {
                    if (id != attachment)
                    {
                        previousCallbacks.emplace_back(listener, _UpdateFor(session.context.sessionId, session, {}, id));
                    }
                }
            }
            existing = _UpdateFor(session.context.sessionId, session, {}, attachment);
            _LogCwdLocked(session, attachment, CwdDiagnosticStage::ContextObserved, CwdDiagnosticOutcome::Observed);
        }

        for (const auto& [listener, update] : previousCallbacks)
        {
            listener(update);
        }
        if (contextChanged || existing->presentation)
        {
            initialCallback(*existing);
        }
        _Refresh(existing->sessionId, ActivationEvent::PaneConnected, true);
        return attachment;
    }

    void ProviderBroker::Detach(const AttachmentId attachment)
    {
        std::string sessionId;
        std::vector<std::pair<Callback, BrokerUpdate>> notifications;
        bool workingDirectoryChanged = false;
        {
            std::lock_guard lock{ _mutex };
            const auto attached = _attachmentSessions.find(attachment);
            if (attached == _attachmentSessions.end())
            {
                return;
            }
            if (const auto found = _sessions.find(attached->second); found != _sessions.end())
            {
                auto& session = found->second;
                session.callbacks.erase(attachment);
                const auto selectionRemoved = session.visibleFieldsByAttachment.erase(attachment) != 0;
                session.activeAgentWorkingDirectories.erase(attachment);
                if (session.callbacks.empty())
                {
                    session.activeAgentWorkingDirectories.clear();
                    session.agentActive = false;
                    session.agentWorkingDirectory.reset();
                    for (auto& [_, provider] : session.providers)
                    {
                        provider.generation = _nextGeneration++;
                        provider.pending.reset();
                    }
                    _InvalidateGitStatusWorkingDirectoryLocked(session);
                    ++session.updateSequence;
                    session.detachedAt = std::chrono::steady_clock::now();
                }
                else
                {
                    workingDirectoryChanged = _RecomputeAgentWorkingDirectoryLocked(session);
                    if (workingDirectoryChanged || selectionRemoved)
                    {
                        sessionId = attached->second;
                        if (!workingDirectoryChanged)
                        {
                            ++session.updateSequence;
                        }
                        notifications = _NotificationsFor(sessionId, session);
                    }
                }
            }
            _attachmentSessions.erase(attached);
            _PruneDetachedSessionsLocked();
        }
        for (const auto& [callback, update] : notifications)
        {
            callback(update);
        }
        if (!sessionId.empty())
        {
            if (workingDirectoryChanged)
            {
                _Refresh(sessionId, ActivationEvent::WorkingDirectoryChanged, false, "com.microsoft.intelligent-terminal.git-status");
            }
            else
            {
                _Refresh(sessionId, ActivationEvent::ManualRefresh, false);
            }
        }
    }

    void ProviderBroker::UpdateContext(
        const AttachmentId attachment,
        std::filesystem::path workingDirectory,
        const bool authoritative,
        std::optional<std::string> shellType)
    {
        std::string sessionId;
        std::vector<std::pair<Callback, BrokerUpdate>> notifications;
        {
            std::lock_guard lock{ _mutex };
            const auto attached = _attachmentSessions.find(attachment);
            if (attached == _attachmentSessions.end())
            {
                return;
            }
            auto& session = _sessions.at(attached->second);
            if (session.context.workingDirectory == workingDirectory &&
                session.context.workingDirectoryAuthoritative == authoritative &&
                session.context.shellType == shellType)
            {
                return;
            }
            session.context.workingDirectory = std::move(workingDirectory);
            session.context.workingDirectoryAuthoritative = authoritative;
            session.context.shellType = std::move(shellType);
            ++session.contextRevision;
            ++session.updateSequence;
            _InvalidateGitStatusWorkingDirectoryLocked(session);
            _LogCwdLocked(session, attachment, CwdDiagnosticStage::ContextObserved, CwdDiagnosticOutcome::Changed);
            sessionId = session.context.sessionId;
            notifications = _NotificationsFor(sessionId, session);
        }
        for (const auto& [callback, update] : notifications)
        {
            callback(update);
        }
        _Refresh(sessionId, ActivationEvent::WorkingDirectoryChanged, false);
    }

    void ProviderBroker::UpdateFirstPartyFields(
        const AttachmentId attachment,
        std::unordered_map<std::string, std::string> fields)
    {
        std::string sessionId;
        std::vector<std::pair<Callback, BrokerUpdate>> notifications;
        {
            std::lock_guard lock{ _mutex };
            const auto attached = _attachmentSessions.find(attachment);
            if (attached == _attachmentSessions.end())
            {
                return;
            }
            auto& session = _sessions.at(attached->second);
            if (session.context.firstPartyFields == fields)
            {
                return;
            }

            session.context.firstPartyFields = std::move(fields);
            ++session.contextRevision;
            for (auto& [_, provider] : session.providers)
            {
                provider.generation = _nextGeneration++;
                provider.pending.reset();
            }
            ++session.updateSequence;
            sessionId = attached->second;
            notifications = _NotificationsFor(sessionId, session);
        }

        for (const auto& [callback, update] : notifications)
        {
            callback(update);
        }
        _Refresh(sessionId, ActivationEvent::ManualRefresh, false);
    }

    void ProviderBroker::UpdateAgentWorkingDirectory(
        const AttachmentId attachment,
        bool agentActive,
        std::optional<std::string> workingDirectory)
    {
        if (!agentActive || (workingDirectory && workingDirectory->empty()))
        {
            workingDirectory.reset();
        }
        std::string sessionId;
        std::vector<std::pair<Callback, BrokerUpdate>> notifications;
        {
            std::lock_guard lock{ _mutex };
            const auto attached = _attachmentSessions.find(attachment);
            if (attached == _attachmentSessions.end())
            {
                return;
            }
            auto& session = _sessions.at(attached->second);
            if (agentActive)
            {
                session.activeAgentWorkingDirectories.insert_or_assign(attachment, std::move(workingDirectory));
            }
            else
            {
                session.activeAgentWorkingDirectories.erase(attachment);
            }
            if (!_RecomputeAgentWorkingDirectoryLocked(session))
            {
                return;
            }
            _LogCwdLocked(session, attachment, CwdDiagnosticStage::AgentSelected, CwdDiagnosticOutcome::Changed);
            sessionId = attached->second;
            notifications = _NotificationsFor(sessionId, session);
        }
        for (const auto& [callback, update] : notifications)
        {
            callback(update);
        }
        _Refresh(sessionId, ActivationEvent::WorkingDirectoryChanged, false, "com.microsoft.intelligent-terminal.git-status");
    }

    uint64_t ProviderBroker::_CwdTokenLocked(const std::filesystem::path& path)
    {
        // Keep path-to-token associations in memory; only the token reaches the diagnostic file.
        if (path.empty())
        {
            return 0;
        }
        if (const auto found = _cwdTokens.find(path); found != _cwdTokens.end())
        {
            return found->second;
        }
        if (_cwdTokens.size() >= 256)
        {
            return 0;
        }
        const auto token = _nextCwdToken++;
        _cwdTokens.emplace(path, token);
        return token;
    }

    void ProviderBroker::_LogCwdLocked(
        const SessionState& session,
        const AttachmentId attachment,
        const CwdDiagnosticStage stage,
        const CwdDiagnosticOutcome outcome,
        std::optional<std::filesystem::path> observedPath,
        const uint64_t updateSequence,
        const uint64_t requestId,
        const std::optional<uint64_t> outputCwdToken,
        const std::optional<uint64_t> contextRevision) noexcept
    {
        if (!_diagnosticLog || !_diagnosticLog->Enabled())
        {
            return;
        }
        try
        {
            ProviderDiagnosticRecord record;
            record.event = ProviderDiagnosticEvent::Cwd;
            record.timestamp = ProviderDiagnosticTimestamp();
            record.processId = GetCurrentProcessId();
            record.processEpoch = _processEpoch;
            record.sessionToken = session.sessionIncarnation;
            record.attachmentId = attachment;
            record.hostRequestId = requestId;
            record.contextRevision = contextRevision.value_or(session.contextRevision);
            record.updateSequence = updateSequence ? updateSequence : session.updateSequence;
            record.cwdStage = stage;
            record.cwdOutcome = outcome;
            record.workingDirectoryAuthoritative = session.context.workingDirectoryAuthoritative;
            record.agentActive = session.agentActive;
            record.shellCwdToken = _CwdTokenLocked(session.context.workingDirectory);
            if (session.agentWorkingDirectory && !session.agentWorkingDirectory->empty())
            {
                record.agentCwdToken = _CwdTokenLocked(std::filesystem::path{ _ToWide(*session.agentWorkingDirectory) });
            }
            record.cwdSource = session.agentActive                           ? CwdDiagnosticSource::Agent :
                               session.context.workingDirectoryAuthoritative ? CwdDiagnosticSource::Shell :
                                                                               CwdDiagnosticSource::None;
            if (outputCwdToken)
            {
                record.cwdToken = *outputCwdToken;
            }
            else if (observedPath)
            {
                record.cwdToken = _CwdTokenLocked(*observedPath);
            }
            else if (stage == CwdDiagnosticStage::ContextObserved ||
                     stage == CwdDiagnosticStage::AgentSelected)
            {
                record.cwdToken = record.cwdSource == CwdDiagnosticSource::Agent ? record.agentCwdToken :
                                  record.cwdSource == CwdDiagnosticSource::Shell ? record.shellCwdToken :
                                                                                   0;
            }
            record.cwdTokenLimitReached = _cwdTokens.size() >= 256;
            _diagnosticLog->TryLog(record);
        }
        catch (...)
        {
        }
    }

    void ProviderBroker::TraceCwd(
        const std::string_view sessionId,
        const AttachmentId attachment,
        const CwdDiagnosticStage stage,
        const CwdDiagnosticOutcome outcome,
        std::optional<std::filesystem::path> observedPath,
        const uint64_t updateSequence,
        const std::optional<uint64_t> outputCwdToken,
        const std::optional<uint64_t> contextRevision)
    {
        if (!_diagnosticLog || !_diagnosticLog->Enabled())
        {
            return;
        }
        try
        {
            std::lock_guard lock{ _mutex };
            if (const auto session = _sessions.find(std::string{ sessionId }); session != _sessions.end())
            {
                _LogCwdLocked(session->second, attachment, stage, outcome, std::move(observedPath), updateSequence, 0, outputCwdToken, contextRevision);
            }
        }
        catch (...)
        {
        }
    }

    bool ProviderBroker::DiagnosticsEnabled() const noexcept
    {
        return _diagnosticLog && _diagnosticLog->Enabled();
    }

    void ProviderBroker::_InvalidateGitStatusWorkingDirectoryLocked(SessionState& session)
    {
        for (auto& [id, provider] : session.providers)
        {
            if (std::any_of(_providers.begin(), _providers.end(), [&](const auto& registration) {
                    return registration.manifest.id == id && _IsBuiltInGitStatus(registration);
                }))
            {
                provider.generation = _nextGeneration++;
                provider.pending.reset();
                if (provider.snapshot)
                {
                    _ClearGitStatusCwdDependentFields(*provider.snapshot);
                }
            }
        }
    }

    bool ProviderBroker::_RecomputeAgentWorkingDirectoryLocked(SessionState& session)
    {
        const auto agentActive = !session.activeAgentWorkingDirectories.empty();
        std::optional<std::string> cwd;
        if (agentActive && session.callbacks.size() == 1)
        {
            cwd = session.activeAgentWorkingDirectories.begin()->second;
        }
        if (session.agentActive == agentActive && session.agentWorkingDirectory == cwd)
        {
            return false;
        }
        session.agentActive = agentActive;
        session.agentWorkingDirectory = std::move(cwd);
        ++session.updateSequence;
        _InvalidateGitStatusWorkingDirectoryLocked(session);
        return true;
    }

    void ProviderBroker::Activate(const AttachmentId attachment)
    {
        Notify(attachment, ActivationEvent::TabActivated);
    }

    void ProviderBroker::Notify(
        const AttachmentId attachment,
        const ActivationEvent reason)
    {
        std::string sessionId;
        {
            std::lock_guard lock{ _mutex };
            if (const auto found = _attachmentSessions.find(attachment); found != _attachmentSessions.end())
            {
                sessionId = found->second;
            }
        }
        if (!sessionId.empty())
        {
            _Refresh(sessionId, reason, false);
        }
    }

    void ProviderBroker::_Refresh(
        const std::string& sessionId,
        const ActivationEvent reason,
        const bool initial,
        const std::string_view onlyProvider)
    {
        struct Pending
        {
            Registration provider;
            Request request;
            uint64_t generation{ 0 };
        };
        std::vector<Pending> pending;
        {
            std::lock_guard lock{ _mutex };
            const auto found = _sessions.find(sessionId);
            if (found == _sessions.end() || found->second.callbacks.empty())
            {
                return;
            }
            auto& session = found->second;
            for (const auto& provider : _providers)
            {
                if (!onlyProvider.empty() && provider.manifest.id != onlyProvider)
                {
                    continue;
                }
                const auto builtInGitStatus = _IsBuiltInGitStatus(provider);
                if (!onlyProvider.empty() && !builtInGitStatus)
                {
                    continue;
                }
                auto activation = reason;
                if (!_Handles(provider.manifest, activation))
                {
                    if (!initial || !_Handles(provider.manifest, ActivationEvent::ManualRefresh))
                    {
                        continue;
                    }
                    activation = ActivationEvent::ManualRefresh;
                }

                auto visibleFieldsForProvider = _VisibleFieldsForSession(session, provider);
                auto& providerState = session.providers[provider.manifest.id];
                // _UpdateFor already projects host fields on context changes.
                // Invalidate any older Git work, but never queue a process for
                // a command completion or tab activation with nothing to query.
                if (_SkipExecution(visibleFieldsForProvider, builtInGitStatus))
                {
                    providerState.generation = _nextGeneration++;
                    providerState.pending.reset();
                    providerState.snapshot.reset();
                    continue;
                }
                const auto generation = _nextGeneration++;
                providerState.generation = generation;
                Request request;
                request.hostRequestId = _nextRequest++;
                request.diagnosticSessionToken = session.sessionIncarnation;
                request.requestId =
                    std::to_string(_processEpoch) + "-" + std::to_string(request.hostRequestId);
                request.providerId = provider.manifest.id;
                request.processEpoch = _processEpoch;
                request.sessionId = session.context.sessionId;
                request.reason = activation;
                request.workingDirectory = session.context.workingDirectory;
                request.workingDirectoryAuthoritative = session.context.workingDirectoryAuthoritative;
                request.contextRevision = session.contextRevision;
                request.shellType = session.context.shellType;
                request.firstPartyFields = session.context.firstPartyFields;
                if (builtInGitStatus)
                {
                    const auto binary = _gitBinary ? _gitBinary->u8string() : std::u8string{};
                    request.firstPartyFields.insert_or_assign("gitBinary", std::string{ binary.begin(), binary.end() });
                    if (session.agentActive)
                    {
                        request.firstPartyFields.insert_or_assign("agentCwdActive", "true");
                        if (session.agentWorkingDirectory)
                        {
                            request.firstPartyFields.insert_or_assign("agentWorkingDirectory", *session.agentWorkingDirectory);
                        }
                    }
                }
                request.visibleFields = std::move(visibleFieldsForProvider);
                if (providerState.running)
                {
                    providerState.pending = PendingRequest{ std::move(request), generation };
                    continue;
                }
                providerState.running = true;
                providerState.runningGeneration = generation;
                pending.push_back(Pending{ provider, std::move(request), generation });
            }
        }

        for (auto& work : pending)
        {
            _Enqueue(
                [this,
                 provider = std::move(work.provider),
                 request = std::move(work.request),
                 generation = work.generation]() mutable {
                    _RunProvider(std::move(provider), std::move(request), generation);
                });
        }
    }

    void ProviderBroker::_RunProvider(
        Registration provider,
        Request request,
        const uint64_t generation)
    {
        const auto diagnosticsEnabled =
            _diagnosticLog && _diagnosticLog->Enabled() && _IsDiagnosticEligible(provider);
        ProviderDiagnosticRecord diagnosticRecord;
        if (diagnosticsEnabled)
        {
            diagnosticRecord.event = ProviderDiagnosticEvent::Invocation;
            diagnosticRecord.timestamp = ProviderDiagnosticTimestamp();
            diagnosticRecord.processId = GetCurrentProcessId();
            diagnosticRecord.processEpoch = _processEpoch;
            diagnosticRecord.hostRequestId = request.hostRequestId;
            diagnosticRecord.sessionToken = request.diagnosticSessionToken;
            diagnosticRecord.generation = generation;
            diagnosticRecord.contextRevision = request.contextRevision;
            diagnosticRecord.providerVersion = ParseProviderDiagnosticVersion(provider.manifest.version);
            diagnosticRecord.activationReason = request.reason;
            diagnosticRecord.selectedFields = _FieldMask(request.visibleFields);
            diagnosticRecord.catalogOrigin = provider.origin == RegistrationOrigin::BuiltInCatalog;
        }

        std::vector<std::string> diagnostics;
        const auto serialized = SerializeRequest(request, provider.manifest);
        std::optional<Snapshot> snapshot;
        if (!serialized)
        {
            diagnostics = serialized.errors;
        }
        else
        {
            const auto started = std::chrono::steady_clock::now();
            const auto command = _runner.Run(provider.manifest, *serialized.value, ProviderTimeout);
            const auto finished = std::chrono::steady_clock::now();
            if (diagnosticsEnabled)
            {
                diagnosticRecord.runnerAttempted = true;
                diagnosticRecord.durationMicroseconds = static_cast<uint64_t>(
                    std::chrono::duration_cast<std::chrono::microseconds>(finished - started).count());
                diagnosticRecord.runnerStatus = command.status;
                diagnosticRecord.processStarted = command.processStarted;
                diagnosticRecord.exitCode = command.exitCode;
                diagnosticRecord.exitCodeValid = command.exitCodeValid;
                diagnosticRecord.win32Error = command.win32Error;
                diagnosticRecord.win32ErrorValid = command.win32ErrorValid;
                diagnosticRecord.outputLimitObserved = command.outputLimitObserved;
                diagnosticRecord.standardOutputExceeded = command.standardOutputExceeded;
                diagnosticRecord.standardErrorExceeded = command.standardErrorExceeded;
            }
            if (command.status != CommandResult::Status::Completed || command.exitCode != 0)
            {
                diagnostics.emplace_back(
                    "Provider '" + provider.manifest.id + "' failed with status " +
                    std::to_string(static_cast<int>(command.status)) +
                    " and exit code " + std::to_string(command.exitCode));
            }
            else
            {
                const auto parsed = ParseSnapshot(
                    command.standardOutput,
                    provider.manifest,
                    request.requestId);
                if (parsed)
                {
                    snapshot = *parsed.value;
                    if (diagnosticsEnabled)
                    {
                        diagnosticRecord.parseOutcome = ProviderParseOutcome::Valid;
                        diagnosticRecord.returnedFields = _FieldMask(*snapshot);
                    }
                    if (const auto status = request.firstPartyFields.find("agentStatusId");
                        status != request.firstPartyFields.end())
                    {
                        snapshot->agentStatus = status->second;
                    }
                }
                else
                {
                    if (diagnosticsEnabled)
                    {
                        diagnosticRecord.parseOutcome = ProviderParseOutcome::Invalid;
                    }
                    diagnostics.insert(diagnostics.end(), parsed.errors.begin(), parsed.errors.end());
                }
            }
            if (!command.standardError.empty())
            {
                diagnostics.emplace_back(command.standardError);
            }
        }

        std::vector<std::pair<Callback, BrokerUpdate>> notifications;
        std::optional<PendingRequest> next;
        auto disposition = ProviderBrokerDisposition::NotApplicable;
        std::optional<std::filesystem::path> resultCwd;
        if (diagnosticsEnabled && snapshot)
        {
            if (const auto field = snapshot->fields.find("workingDirectory");
                field != snapshot->fields.end())
            {
                if (const auto value = std::get_if<std::string>(&field->second))
                {
                    try
                    {
                        const auto decoded = _ToWide(*value);
                        if (!decoded.empty())
                        {
                            resultCwd = std::filesystem::path{ decoded };
                        }
                    }
                    catch (...)
                    {
                    }
                }
            }
        }
        {
            std::lock_guard lock{ _mutex };
            const auto session = _sessions.find(request.sessionId);
            if (session == _sessions.end())
            {
                disposition = ProviderBrokerDisposition::SessionMissing;
            }
            else
            {
                const auto state = session->second.providers.find(provider.manifest.id);
                if (state == session->second.providers.end())
                {
                    disposition = ProviderBrokerDisposition::ProviderStateMissing;
                }
                else if (!state->second.running ||
                         state->second.runningGeneration != generation)
                {
                    disposition = ProviderBrokerDisposition::RunningGenerationMismatch;
                }
                else
                {
                    state->second.running = false;
                    if (state->second.generation != generation)
                    {
                        disposition = ProviderBrokerDisposition::GenerationMismatch;
                    }
                    else if (session->second.contextRevision != request.contextRevision)
                    {
                        disposition = ProviderBrokerDisposition::ContextRevisionMismatch;
                    }
                    else
                    {
                        disposition = ProviderBrokerDisposition::Accepted;
                        if (resultCwd && snapshot)
                        {
                            try
                            {
                                snapshot->diagnosticCwdToken = _CwdTokenLocked(*resultCwd);
                            }
                            catch (...)
                            {
                            }
                        }
                        state->second.snapshot = std::move(snapshot);
                        ++session->second.updateSequence;
                        notifications = _NotificationsFor(request.sessionId, session->second, diagnostics);
                    }

                    if (state->second.pending)
                    {
                        next = std::move(state->second.pending);
                        state->second.pending.reset();
                        state->second.running = true;
                        state->second.runningGeneration = next->generation;
                    }
                }
            }
            if (diagnosticsEnabled && session != _sessions.end())
            {
                _LogCwdLocked(
                    session->second,
                    0,
                    CwdDiagnosticStage::ProviderResult,
                    disposition == ProviderBrokerDisposition::Accepted ? CwdDiagnosticOutcome::Accepted : CwdDiagnosticOutcome::Stale,
                    std::move(resultCwd),
                    session->second.updateSequence,
                    request.hostRequestId);
            }
        }

        if (diagnosticsEnabled)
        {
            diagnosticRecord.brokerDisposition = disposition;
            _diagnosticLog->TryLog(diagnosticRecord);
        }
        for (const auto& [callback, update] : notifications)
        {
            callback(update);
        }
        if (next)
        {
            _Enqueue(
                [this,
                 provider = std::move(provider),
                 request = std::move(next->request),
                 generation = next->generation]() mutable {
                    _RunProvider(std::move(provider), std::move(request), generation);
                });
        }
    }

    void ProviderBroker::_PruneDetachedSessionsLocked()
    {
        const auto oldestRetained = std::chrono::steady_clock::now() - DetachedSessionRetention;
        std::erase_if(_sessions, [&](const auto& item) {
            const auto& session = item.second;
            return session.callbacks.empty() &&
                   session.detachedAt &&
                   *session.detachedAt <= oldestRetained;
        });
    }

    std::vector<std::string> ProviderBroker::_VisibleFieldsForSession(
        const SessionState& state,
        const Registration& provider,
        const std::optional<AttachmentId> onlyAttachment) const
    {
        std::vector<std::string> fields;
        const auto defaults = _visibleFields.find(provider.manifest.id);
        for (const auto& field : provider.manifest.fields)
        {
            const auto selectedFor = [&](const AttachmentId attachment) {
                if (const auto owner = state.visibleFieldsByAttachment.find(attachment);
                    owner != state.visibleFieldsByAttachment.end())
                {
                    if (const auto selected = owner->second.find(provider.manifest.id);
                        selected != owner->second.end())
                    {
                        return selected->second.contains(field.id);
                    }
                }
                return defaults != _visibleFields.end() ?
                           defaults->second.contains(field.id) :
                           field.defaultVisible;
            };
            // A request serves the union of the attached views. A presentation
            // uses just its own selection, even while another view needs Git.
            if (onlyAttachment || state.callbacks.empty() ?
                    selectedFor(onlyAttachment.value_or(0)) :
                    std::any_of(state.callbacks.begin(), state.callbacks.end(), [&](const auto& item) {
                        return selectedFor(item.first);
                    }))
            {
                fields.emplace_back(field.id);
            }
        }
        return fields;
    }

    void ProviderBroker::_ProjectHostDirectoryLocked(const SessionState& state, Snapshot& snapshot)
    {
        // Match GitStatus/provider.ps1: an active agent owns the directory even
        // when its path is unknown or ambiguous. Never fall back to the shell then.
        std::wstring agentDirectory;
        std::wstring_view directory;
        if (state.agentActive)
        {
            if (!state.agentWorkingDirectory || state.agentWorkingDirectory->size() > MaximumFieldValueSize)
            {
                return;
            }
            agentDirectory = _ToWide(*state.agentWorkingDirectory);
            directory = agentDirectory;
        }
        else if (state.context.workingDirectoryAuthoritative)
        {
            directory = state.context.workingDirectory.native();
        }

        // Preserve the provider contract's UTF-8 byte limit and reject invalid
        // input rather than displaying a truncated or lossy path.
        if (directory.size() > MaximumFieldValueSize || directory.find(L'\0') != std::wstring_view::npos ||
            std::ranges::all_of(directory, [](const wchar_t ch) { return std::iswspace(ch) != 0; }))
        {
            return;
        }
        std::array<char, MaximumFieldValueSize> buffer;
        const auto bytes = WideCharToMultiByte(
            CP_UTF8,
            WC_ERR_INVALID_CHARS,
            directory.data(),
            static_cast<int>(directory.size()),
            buffer.data(),
            static_cast<int>(buffer.size()),
            nullptr,
            nullptr);
        if (bytes > 0)
        {
            snapshot.fields.emplace("workingDirectory", std::string{ buffer.data(), static_cast<size_t>(bytes) });
            if (DiagnosticsEnabled())
            {
                snapshot.diagnosticCwdToken = _CwdTokenLocked(std::filesystem::path{ directory });
            }
        }
    }

    std::vector<std::pair<ProviderBroker::Callback, BrokerUpdate>> ProviderBroker::_NotificationsFor(
        const std::string& sessionId,
        const SessionState& state,
        const std::vector<std::string>& diagnostics)
    {
        std::vector<std::pair<Callback, BrokerUpdate>> notifications;
        notifications.reserve(state.callbacks.size());
        for (const auto& [attachment, callback] : state.callbacks)
        {
            notifications.emplace_back(callback, _UpdateFor(sessionId, state, diagnostics, attachment));
        }
        return notifications;
    }

    BrokerUpdate ProviderBroker::_UpdateFor(
        const std::string& sessionId,
        const SessionState& state,
        std::vector<std::string> diagnostics,
        const AttachmentId attachment)
    {
        std::unordered_map<std::string, Snapshot> snapshots;
        for (const auto& [id, provider] : state.providers)
        {
            if (provider.snapshot)
            {
                snapshots.emplace(id, *provider.snapshot);
            }
        }
        for (const auto& provider : _providers)
        {
            if (_IsBuiltInGitStatus(provider))
            {
                auto& snapshot = snapshots[provider.manifest.id];
                const auto fields = _VisibleFieldsForSession(state, provider, attachment);
                if (_OnlyHostFields(fields))
                {
                    // A previous selection may have left a Git tooltip behind.
                    snapshot = {};
                    if (std::ranges::find(fields, "workingDirectory") != fields.end())
                    {
                        _ProjectHostDirectoryLocked(state, snapshot);
                    }
                }
                // Host-owned status must not disappear while Git refreshes or fails.
                snapshot.fields.erase("agentStatus");
                snapshot.agentStatus.clear();
                if (const auto status = state.context.firstPartyFields.find("agentStatus");
                    status != state.context.firstPartyFields.end() && !status->second.empty())
                {
                    snapshot.fields.emplace("agentStatus", status->second);
                    if (const auto id = state.context.firstPartyFields.find("agentStatusId");
                        id != state.context.firstPartyFields.end())
                    {
                        snapshot.agentStatus = id->second;
                    }
                }
            }
        }
        auto visibleFields = _visibleFields;
        if (const auto selection = state.visibleFieldsByAttachment.find(attachment);
            selection != state.visibleFieldsByAttachment.end())
        {
            for (const auto& [provider, fields] : selection->second)
            {
                visibleFields.insert_or_assign(provider, fields);
            }
        }
        uint64_t cwdToken = 0;
        if (const auto fields = visibleFields.find("com.microsoft.intelligent-terminal.git-status");
            fields == visibleFields.end() || fields->second.contains("workingDirectory"))
        {
            if (const auto snapshot = snapshots.find("com.microsoft.intelligent-terminal.git-status");
                snapshot != snapshots.end() && snapshot->second.fields.contains("workingDirectory"))
            {
                cwdToken = snapshot->second.diagnosticCwdToken;
            }
        }
        return BrokerUpdate{
            sessionId,
            state.sessionIncarnation,
            state.contextRevision,
            state.updateSequence,
            ComposePresentation(_providers, snapshots, visibleFields, _fieldDisplayNames),
            std::move(diagnostics),
            cwdToken
        };
    }

    std::optional<Presentation> ProviderBroker::OverlayAgentStatus(
        const std::optional<Presentation>& presentation,
        const std::wstring_view text,
        const std::string_view status)
    {
        auto result = presentation.value_or(Presentation{});
        const auto defaultTooltip = result.tooltip.empty() || result.tooltip == result.text;
        for (auto range = result.agentStatusRanges.rbegin(); range != result.agentStatusRanges.rend(); ++range)
        {
            if (range->length == 0 || range->start >= result.text.size() ||
                range->length > result.text.size() - range->start)
            {
                throw std::invalid_argument{ "Invalid agent status text range" };
            }
            auto start = range->start;
            auto length = range->length;
            if (start + length < result.text.size() && result.text[start + length] == L'\n')
            {
                ++length;
            }
            else if (start != 0 && result.text[start - 1] == L'\n')
            {
                --start;
                ++length;
            }
            const auto end = start + length;
            for (auto field = result.fieldRanges.begin(); field != result.fieldRanges.end();)
            {
                if (field->start >= end)
                {
                    field->start -= length;
                    ++field;
                }
                else if (field->start <= start && field->length <= start - field->start)
                {
                    ++field;
                }
                else
                {
                    field = result.fieldRanges.erase(field);
                }
            }
            result.text.erase(start, length);
        }
        result.agentStatusRanges.clear();
        result.agentStatus.clear();
        if (!text.empty())
        {
            const auto prefixLength = text.size() + (result.text.empty() ? 0 : 1);
            for (auto& field : result.fieldRanges)
            {
                field.start += prefixLength;
            }
            if (!result.text.empty())
            {
                result.text.insert(0, L"\n");
            }
            result.text.insert(0, text);
            result.agentStatusRanges.push_back({ 0, text.size() });
            result.agentStatus = status;
            result.fieldRanges.insert(result.fieldRanges.begin(), { "agentStatus", 0, text.size() });
        }
        if (result.text.empty())
        {
            return std::nullopt;
        }
        result.accessibilityText = result.text;
        result.tooltip = defaultTooltip ? result.text : result.text + L"\n" + result.tooltip;
        return result;
    }

    std::optional<Presentation> ProviderBroker::ComposePresentation(
        const std::vector<Registration>& providers,
        const std::unordered_map<std::string, Snapshot>& snapshots,
        const VisibleFieldMap& visibleFields,
        const FieldDisplayNameMap& fieldDisplayNames)
    {
        Presentation result;
        for (const auto& provider : providers)
        {
            const auto snapshot = snapshots.find(provider.manifest.id);
            if (snapshot == snapshots.end())
            {
                continue;
            }
            const auto selectedFields = visibleFields.find(provider.manifest.id);
            for (const auto& field : provider.manifest.fields)
            {
                const auto visible = selectedFields != visibleFields.end() ?
                                         selectedFields->second.contains(field.id) :
                                         field.defaultVisible;
                if (!visible)
                {
                    continue;
                }
                if (const auto value = snapshot->second.fields.find(field.id);
                    value != snapshot->second.fields.end())
                {
                    const auto valueText = _ValueText(value->second);
                    _Append(result.text, valueText, L"\n");
                    if (!valueText.empty())
                    {
                        result.fieldRanges.push_back({ field.id, result.text.size() - valueText.size(), valueText.size() });
                    }
                    if (field.id == "agentStatus" && !valueText.empty())
                    {
                        result.agentStatusRanges.push_back({ result.text.size() - valueText.size(), valueText.size() });
                        result.agentStatus = snapshot->second.agentStatus;
                    }

                    auto displayName = field.displayName;
                    if (const auto providerNames = fieldDisplayNames.find(provider.manifest.id);
                        providerNames != fieldDisplayNames.end())
                    {
                        if (const auto localizedName = providerNames->second.find(field.id);
                            localizedName != providerNames->second.end())
                        {
                            displayName = localizedName->second;
                        }
                    }

                    auto accessibilityText = _ToWide(displayName);
                    accessibilityText.append(L": ");
                    accessibilityText.append(valueText);
                    _Append(result.accessibilityText, accessibilityText, L", ");
                }
            }
            if (snapshot->second.tooltip)
            {
                _Append(
                    result.tooltip,
                    _ToWide(*snapshot->second.tooltip),
                    L"\n");
            }
        }
        if (result.text.empty())
        {
            return std::nullopt;
        }
        if (result.tooltip.empty())
        {
            result.tooltip = result.text;
        }
        if (result.accessibilityText.empty())
        {
            result.accessibilityText = result.text;
        }
        return result;
    }
}
