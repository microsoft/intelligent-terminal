// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#include "pch.h"
#include "ContentManager.h"
#include "ContentManager.g.cpp"
#include "TerminalPage.h"
#include "../inc/AgentRegistry.h"

#include <wil/token_helpers.h>
#include <json/json.h>
#include <sstream>

#include "../../types/inc/utils.hpp"

using namespace winrt::Windows::ApplicationModel::DataTransfer;
using namespace winrt::Windows::UI::Xaml;
using namespace winrt::Windows::UI::Xaml::Controls;
using namespace winrt::Windows::UI::Core;
using namespace winrt::Windows::System;
using namespace winrt::Microsoft::Terminal;
using namespace winrt::Microsoft::Terminal::Control;
using namespace winrt::Microsoft::Terminal::Settings::Model;
using namespace winrt::Microsoft::Terminal::TerminalConnection;

namespace winrt::TerminalApp::implementation
{
    ControlInteractivity ContentManager::CreateCore(const Microsoft::Terminal::Control::IControlSettings& settings,
                                                    const IControlAppearance& unfocusedAppearance,
                                                    const TerminalConnection::ITerminalConnection& connection)
    {
        return CreateAgentCliCore(settings, unfocusedAppearance, connection, {});
    }

    ControlInteractivity ContentManager::CreateAgentCliCore(const Microsoft::Terminal::Control::IControlSettings& settings,
                                                            const IControlAppearance& unfocusedAppearance,
                                                            const TerminalConnection::ITerminalConnection& connection,
                                                            const winrt::hstring& providerId,
                                                            const std::string& nativeAgentLaunchLocation)
    {
        const auto createdAtMs = static_cast<uint64_t>(std::chrono::duration_cast<std::chrono::milliseconds>(
                                                          std::chrono::system_clock::now().time_since_epoch())
                                                          .count());
        ControlInteractivity content{ settings, unfocusedAppearance, connection };
        content.Closed({ get_weak(), &ContentManager::_closedHandler });

        {
            std::lock_guard lock{ _mutex };
            auto& entry = _content.emplace(content.Id(), TerminalContent{ content, providerId, createdAtMs, ++_nativeAgentPaneCreationSequence, nativeAgentLaunchLocation }).first->second;
            if (connection)
            {
                entry.restoreConnection = winrt::make_weak(connection);
                if (const auto pending = _pendingCopilotResumeReceivers.find(connection.SessionId());
                    pending != _pendingCopilotResumeReceivers.end() && pending->second.connection.get() == connection)
                {
                    entry.copilotResumeReceiver = std::move(pending->second);
                    _pendingCopilotResumeReceivers.erase(pending);
                }
            }
        }
        // ControlCore delivers parsed output outside its terminal write lock.
        // This content-owned subscriber runs before any UI-thread dispatch and
        // remains attached when the same content moves between tabs/windows.
        content.Core().VtSequenceReceived([weakThis = get_weak(), id = content.Id()](const winrt::Windows::Foundation::IInspectable& sender, const winrt::hstring& sequence) {
            constexpr std::wstring_view prefix = L"osc:7577;";
            if (std::wstring_view{ sequence }.starts_with(prefix))
            {
                if (const auto manager = weakThis.get())
                {
                    if (const auto source = sender.try_as<ITerminalConnection>())
                    {
                        manager->ReceiveCopilotResumeReport(id, source, winrt::to_string(std::wstring_view{ sequence }.substr(prefix.size())));
                    }
                }
            }
        });

        return content;
    }

    ControlInteractivity ContentManager::TryLookupCore(uint64_t id)
    {
        std::lock_guard lock{ _mutex };
        const auto it = _content.find(id);
        return it != _content.end() ? it->second.core : ControlInteractivity{ nullptr };
    }

    bool ContentManager::TrackResumeDisposal(uint64_t contentId)
    {
        std::lock_guard lock{ _mutex };
        const auto found = _content.find(contentId);
        if (found == _content.end())
        {
            return false;
        }
        found->second.trackResumeDisposal = true;
        return true;
    }

    void ContentManager::RegisterCopilotResumeReports(const ITerminalConnection& connection, const winrt::hstring& providerId, std::string token)
    {
        const auto provider = ::Microsoft::Terminal::Settings::Model::AgentRegistry::CanonicalNativeAgentProviderId(providerId);
        if (provider != L"copilot")
        {
            return; // No other provider admission rule is enabled.
        }
        std::lock_guard lock{ _mutex };
        CopilotResumeRegistration registration{ winrt::make_weak(connection), ::Microsoft::Terminal::CopilotResume::Receiver{ std::move(token) }, winrt::hstring{ provider } };
        std::erase_if(_pendingCopilotResumeReceivers, [](const auto& entry) { return !entry.second.connection.get(); });
        _pendingCopilotResumeReceivers.insert_or_assign(connection.SessionId(), std::move(registration));
    }

    void ContentManager::ReceiveCopilotResumeReport(const uint64_t contentId, const ITerminalConnection& connection, const std::string_view report)
    {
        std::lock_guard lock{ _mutex };
        const auto found = _content.find(contentId);
        if (found == _content.end() || found->second.restoreConnection.get() != connection)
        {
            return;
        }
        // The ConPTY reader can deliver the first report before Start marks
        // the connection Connected. The registered lifetime is already fenced.
        const auto state = connection.State();
        if (state != ConnectionState::Connecting && state != ConnectionState::Connected)
        {
            return;
        }
        auto& content = found->second;
        if (!content.copilotResumeReceiver)
        {
            if (const auto pending = _pendingCopilotResumeReceivers.find(connection.SessionId());
                pending != _pendingCopilotResumeReceivers.end() && pending->second.connection.get() == connection)
            {
                content.copilotResumeReceiver = std::move(pending->second);
                _pendingCopilotResumeReceivers.erase(pending);
            }
        }
        if (!content.copilotResumeReceiver || content.copilotResumeReceiver->connection.get() != connection)
        {
            return;
        }
        const auto identity = content.copilotResumeReceiver->receiver.Receive(report);
        if (identity)
        {
            content.agentRestoreState = {
                identity->sessionId.empty() ? NativeAgentRestoreState::Kind::Withdrawn : NativeAgentRestoreState::Kind::Exact,
                identity->sessionId,
                identity->cwd,
                content.copilotResumeReceiver->providerId
            };
        }
    }

    ContentManager::NativeAgentRestoreState ContentManager::AgentRestoreStateForContent(const uint64_t contentId) const
    {
        std::lock_guard lock{ _mutex };
        if (const auto found = _content.find(contentId); found != _content.end())
        {
            const auto& content = found->second;
            if (content.copilotResumeReceiver &&
                content.copilotResumeReceiver->connection.get() == content.core.Core().Connection())
            {
                return content.agentRestoreState;
            }
        }
        return {};
    }

    winrt::hstring ContentManager::NativeAgentProviderId(const uint64_t contentId) const
    {
        std::lock_guard lock{ _mutex };
        const auto it = _content.find(contentId);
        return it == _content.end() ? winrt::hstring{} :
               !it->second.explicitNativeAgentProviderId.empty() ?
                   it->second.explicitNativeAgentProviderId : it->second.nativeAgentProviderId;
    }

    winrt::hstring ContentManager::NativeAgentProviderIdForPane(const winrt::guid& paneId) const
    {
        std::lock_guard lock{ _mutex };
        for (const auto& [id, content] : _content)
        {
            const auto connection = content.core.Core().Connection();
            if (connection && connection.SessionId() == paneId)
            {
                return !content.explicitNativeAgentProviderId.empty() ?
                           content.explicitNativeAgentProviderId : content.nativeAgentProviderId;
            }
        }
        return {};
    }

    bool ContentManager::_UsesNativeAgentFallback(const TerminalContent& content) const noexcept
    {
        const auto& provider = content.explicitNativeAgentProviderId.empty() ?
                                   content.nativeAgentProviderId :
                                   content.explicitNativeAgentProviderId;
        return !content.agentHelper && !provider.empty() &&
               (!_nativeAgentSessionEventsEnabled || !::Microsoft::Terminal::Settings::Model::AgentRegistry::SupportsSessionHooks(provider));
    }

    bool ContentManager::UsesNativeAgentFallback(const uint64_t contentId) const
    {
        std::lock_guard lock{ _mutex };
        const auto it = _content.find(contentId);
        return it != _content.end() && _UsesNativeAgentFallback(it->second);
    }

    std::optional<ContentManager::NativeAgentObservationIdentity> ContentManager::NativeAgentObservationForContent(const uint64_t contentId) const
    {
        std::lock_guard lock{ _mutex };
        const auto it = _content.find(contentId);
        if (it == _content.end() || it->second.agentHelper || it->second.observation.modeEpoch == 0)
        {
            return std::nullopt;
        }
        return it->second.observation;
    }

    uint64_t ContentManager::NativeAgentOwnerGenerationForContent(const uint64_t contentId) const
    {
        std::lock_guard lock{ _mutex };
        const auto it = _content.find(contentId);
        return it == _content.end() ? 0 : it->second.ownerGeneration;
    }

    void ContentManager::RecordNativeAgentProgramPublication(const uint64_t contentId, const uint64_t modeEpoch, const std::optional<uint64_t> revision)
    {
        std::lock_guard lock{ _mutex };
        if (const auto it = _content.find(contentId); it != _content.end() && it->second.observation.modeEpoch == modeEpoch)
        {
            auto& identity = it->second.observation;
            if (revision)
            {
                identity.publishedProgramRevision = std::max(identity.publishedProgramRevision, *revision);
            }
            else
            {
                // Fence even an in-flight sessions/list response for the retired foreground.
                identity.retiredProgramRevision = identity.publishedProgramRevision;
            }
        }
    }

    bool ContentManager::MatchesNativeAgentProgramAuthority(const uint64_t contentId, const uint64_t modeEpoch, const uint64_t receiverGeneration, const uint64_t sinceRevision) const
    {
        std::lock_guard lock{ _mutex };
        const auto it = _content.find(contentId);
        if (it == _content.end())
        {
            return false;
        }
        const auto& content = it->second;
        const auto& identity = content.observation;
        return modeEpoch != 0 && identity.modeEpoch == modeEpoch &&
               identity.receiverGeneration == receiverGeneration &&
               content.observationOwnerGeneration == content.ownerGeneration &&
               sinceRevision > identity.retiredProgramRevision;
    }

    bool ContentManager::BeginProgramBadgeCandidate(const uint64_t contentId, const uint64_t modeEpoch, const uint64_t revision)
    {
        std::lock_guard lock{ _mutex };
        if (const auto it = _content.find(contentId); it != _content.end())
        {
            auto& identity = it->second.observation;
            if (identity.modeEpoch == modeEpoch && revision > identity.retiredProgramRevision &&
                (!identity.programBadgeCandidate || revision > *identity.programBadgeCandidate))
            {
                identity.programBadgeCandidate = revision;
                identity.programBadgeApproved.reset();
                return true;
            }
        }
        return false;
    }

    void ContentManager::ResolveProgramBadgeCandidate(const uint64_t contentId, const NativeAgentObservationIdentity& expected, const uint64_t revision, const bool approved, const bool active)
    {
        std::lock_guard lock{ _mutex };
        if (const auto it = _content.find(contentId); it != _content.end())
        {
            auto& content = it->second;
            auto& identity = content.observation;
            if (it->second.observationOwnerGeneration == it->second.ownerGeneration &&
                identity.modeEpoch == expected.modeEpoch && identity.receiverGeneration == expected.receiverGeneration)
            {
                if (identity.programBadgeCandidate == revision && revision > identity.retiredProgramRevision)
                {
                    identity.programBadgeApproved = active;
                }
                if (identity.retiredPendingBadgeCandidate == revision)
                {
                    identity.retiredPendingBadgeCandidate.reset();
                    if (approved)
                    {
                        content.retiredProgressReceipt = content.LegacyProgressFence();
                    }
                    content.pendingRetiredProgressReceipt.reset();
                }
            }
        }
    }

    uint64_t ContentManager::NativeAgentProgressReceipt(const uint64_t contentId) const
    {
        std::lock_guard lock{ _mutex };
        const auto it = _content.find(contentId);
        return it == _content.end() ? 0 : it->second.progressReceipt;
    }

    bool ContentManager::ClaimNativeAgentProgressReceipt(const uint64_t contentId, const uint64_t receipt)
    {
        std::lock_guard lock{ _mutex };
        if (const auto it = _content.find(contentId);
            it != _content.end() && receipt > it->second.publishedProgressReceipt &&
            receipt > it->second.LegacyProgressFence().value_or(0))
        {
            it->second.publishedProgressReceipt = receipt;
            return true;
        }
        return false;
    }

    void ContentManager::RetireNativeAgentBadge(const uint64_t contentId, const uint64_t modeEpoch, const uint64_t promptProgressReceipt)
    {
        std::lock_guard lock{ _mutex };
        if (const auto it = _content.find(contentId); it != _content.end() && it->second.observation.modeEpoch == modeEpoch)
        {
            auto& content = it->second;
            auto& identity = content.observation;
            if (identity.programBadgeCandidate && identity.programBadgeApproved != false)
            {
                if (identity.programBadgeApproved.has_value())
                {
                    content.retiredProgressReceipt = promptProgressReceipt;
                    content.pendingRetiredProgressReceipt.reset();
                }
                else
                {
                    content.pendingRetiredProgressReceipt = promptProgressReceipt;
                }
                if (content.progressReceipt == promptProgressReceipt)
                {
                    content.parsedProgress.reset();
                }
                identity.retiredPendingBadgeCandidate = identity.programBadgeApproved.has_value() ? std::nullopt : identity.programBadgeCandidate;
            }
            identity.programBadgeCandidate.reset();
            identity.programBadgeApproved.reset();
        }
    }

    bool ContentManager::SuppressesNativeAgentLegacyBadge(const uint64_t contentId, const uint64_t receiverGeneration, const bool includeRetiredProgress) const
    {
        std::lock_guard lock{ _mutex };
        if (const auto it = _content.find(contentId); it != _content.end())
        {
            const auto& content = it->second;
            const auto& identity = content.observation;
            return (includeRetiredProgress && content.LegacyProgressFence() == content.progressReceipt) ||
                   (identity.receiverGeneration == receiverGeneration &&
                    content.observationOwnerGeneration == content.ownerGeneration &&
                    identity.programBadgeCandidate && identity.programBadgeApproved != false);
        }
        return false;
    }

    bool ContentManager::SuppressesNativeAgentLegacyPercent(const uint64_t contentId) const
    {
        std::lock_guard lock{ _mutex };
        const auto it = _content.find(contentId);
        if (it != _content.end())
        {
            const auto fence = it->second.LegacyProgressFence();
            return fence && it->second.progressValueReceipt <= *fence;
        }
        return false;
    }

    bool ContentManager::HasPendingProgramBadgeCandidate(const uint64_t contentId, const uint64_t receiverGeneration, const uint64_t modeEpoch, const uint64_t revision) const
    {
        std::lock_guard lock{ _mutex };
        const auto it = _content.find(contentId);
        if (it == _content.end())
        {
            return false;
        }
        const auto& content = it->second;
        const auto& identity = content.observation;
        return identity.receiverGeneration == receiverGeneration && identity.modeEpoch == modeEpoch &&
               content.observationOwnerGeneration == content.ownerGeneration &&
               ((identity.programBadgeCandidate == revision && !identity.programBadgeApproved.has_value()) ||
                identity.retiredPendingBadgeCandidate == revision);
    }

    std::optional<ContentManager::NativeAgentObservationIdentity> ContentManager::RecordNativeAgentProgress(
        const uint64_t contentId,
        const winrt::guid& paneId,
        const uint64_t progressState,
        const uint64_t ownerGeneration,
        uint64_t* const receipt,
        const bool replacesPercent)
    {
        std::lock_guard lock{ _mutex };
        if (const auto it = _content.find(contentId);
            it != _content.end() && !it->second.agentHelper && progressState <= 4 &&
            it->second.ownerGeneration == ownerGeneration)
        {
            if (const auto connection = it->second.core.Core().Connection();
                connection && connection.SessionId() == paneId)
            {
                ++it->second.progressReceipt;
                if (replacesPercent)
                {
                    it->second.progressValueReceipt = it->second.progressReceipt;
                }
                if (receipt)
                {
                    *receipt = it->second.progressReceipt;
                }
                it->second.parsedProgress = std::pair{ paneId, progressState };
                if (it->second.observation.modeEpoch != 0 &&
                    it->second.observationOwnerGeneration == it->second.ownerGeneration)
                {
                    return it->second.observation;
                }
            }
        }
        return std::nullopt;
    }

    std::optional<uint64_t> ContentManager::NativeAgentProgressForContent(const uint64_t contentId) const
    {
        std::lock_guard lock{ _mutex };
        if (const auto it = _content.find(contentId); it != _content.end() && it->second.parsedProgress)
        {
            if (const auto connection = it->second.core.Core().Connection();
                connection && connection.SessionId() == it->second.parsedProgress->first)
            {
                return it->second.parsedProgress->second;
            }
        }
        return std::nullopt;
    }

    void ContentManager::SetExplicitNativeAgentProvider(const uint64_t contentId, const winrt::hstring& providerId)
    {
        std::lock_guard lock{ _mutex };
        if (const auto it = _content.find(contentId); it != _content.end())
        {
            it->second.explicitNativeAgentProviderId = providerId;
        }
    }

    bool ContentManager::RefineNativeAgentLaunchLocation(
        const uint64_t contentId, const winrt::hstring& providerId, const std::string& location)
    {
        std::lock_guard lock{ _mutex };
        if (const auto it = _content.find(contentId);
            it != _content.end() && !location.empty() && !it->second.agentHelper &&
            !it->second.nativeAgentProviderId.empty() &&
            ::Microsoft::Terminal::Settings::Model::AgentRegistry::AgentIdEquals(it->second.nativeAgentProviderId, providerId) &&
            it->second.nativeAgentLaunchLocation.empty() && it->second.observation.agentSessionId.empty() &&
            it->second.observation.qualifiedSessionId.empty() &&
            (it->second.observation.location.empty() || it->second.observation.location == location))
        {
            it->second.nativeAgentLaunchLocation = location;
            if (it->second.observation.modeEpoch != 0)
            {
                it->second.observation.location = location;
            }
            return true;
        }
        return false;
    }

    void ContentManager::ConfirmNativeAgentOwner(
        const uint64_t contentId,
        const winrt::hstring& providerId,
        const std::string& sessionId,
        const std::string& location)
    {
        std::lock_guard lock{ _mutex };
        if (const auto it = _content.find(contentId);
            it != _content.end() && !it->second.agentHelper && !providerId.empty() && !sessionId.empty())
        {
            _ConfirmNativeAgentOwner(it->second, providerId, sessionId, location);
            const auto& identity = it->second.observation;
            const auto& observedSession = identity.agentSessionId.empty() ? identity.qualifiedSessionId : identity.agentSessionId;
            const auto& observedLocation = identity.location.empty() ? identity.qualifiedLocation : identity.location;
            if (!::Microsoft::Terminal::Settings::Model::AgentRegistry::AgentIdEquals(identity.providerId, providerId) ||
                observedSession != sessionId ||
                (!observedLocation.empty() && !location.empty() && observedLocation != location))
            {
                it->second.observationOwnerGeneration.reset();
            }
        }
    }

    void ContentManager::_FenceReplacedNativeAgentProgress(TerminalContent& content)
    {
        const auto& identity = content.observation;
        if (content.LegacyProgressFence() ||
            (identity.programBadgeCandidate && identity.programBadgeApproved != false))
        {
            // An old masked receipt and its value cannot become the replacement's progress.
            content.retiredProgressReceipt = content.progressReceipt;
            content.pendingRetiredProgressReceipt.reset();
            content.parsedProgress.reset();
        }
    }

    void ContentManager::_ConfirmNativeAgentOwner(
        TerminalContent& content,
        const winrt::hstring& providerId,
        const std::string& sessionId,
        const std::string& location)
    {
        if (providerId.empty() || sessionId.empty())
        {
            return;
        }
        content.observation.advisoryHistoryKey = {};
        auto& owner = content.lastConfirmedOwner;
        const auto changed = !owner.sessionId.empty() &&
                             (!::Microsoft::Terminal::Settings::Model::AgentRegistry::AgentIdEquals(owner.providerId, providerId) ||
                              owner.sessionId != sessionId ||
                              (!owner.location.empty() && !location.empty() && owner.location != location));
        if (changed)
        {
            _FenceReplacedNativeAgentProgress(content);
            content.parsedProgress.reset();
            ++content.ownerGeneration;
        }
        // Observation resets are routing changes, not evidence that the OSC owner changed.
        if (changed || owner.sessionId.empty())
        {
            owner = { providerId, sessionId, location };
        }
        else if (!location.empty())
        {
            owner.location = location;
        }
    }

    ContentManager::NativeAgentObservationIdentity ContentManager::AdmitNativeAgentObservation(
        const uint64_t contentId,
        const uint64_t windowId,
        const std::string& tabId,
        const std::string& agentSessionId,
        const std::string& location,
        const bool reset,
        const uint64_t receiverGeneration,
        const winrt::hstring& hookProviderId)
    {
        std::lock_guard lock{ _mutex };
        if (const auto it = _content.find(contentId); it != _content.end() && !it->second.agentHelper)
        {
            const auto provider = _nativeAgentSessionEventsEnabled && !hookProviderId.empty() && !agentSessionId.empty() ?
                                      hookProviderId :
                                  it->second.explicitNativeAgentProviderId.empty() || agentSessionId.empty() ?
                                      it->second.nativeAgentProviderId :
                                      it->second.explicitNativeAgentProviderId;
            if (provider.empty())
            {
                return {};
            }
            auto& identity = it->second.observation;
            const auto& observationLocation = location.empty() ? it->second.nativeAgentLaunchLocation : location;
            // A launch-location fallback is not a newly confirmed execution source.
            _ConfirmNativeAgentOwner(it->second, provider, agentSessionId, location);
            if (reset || identity.modeEpoch == 0 || identity.providerId != provider ||
                identity.windowId != windowId || identity.tabId != tabId ||
                identity.agentSessionId != agentSessionId || identity.location != observationLocation ||
                identity.receiverGeneration != receiverGeneration)
            {
                if (identity.modeEpoch != 0 && it->second.observationOwnerGeneration == it->second.ownerGeneration)
                {
                    _FenceReplacedNativeAgentProgress(it->second);
                }
                const auto retainQualified = identity.providerId == provider &&
                    (agentSessionId.empty() ? identity.agentSessionId.empty() : identity.qualifiedSessionId == agentSessionId) &&
                    (observationLocation.empty() || identity.qualifiedLocation == observationLocation);
                auto qualifiedSessionId = retainQualified ? identity.qualifiedSessionId : std::string{};
                auto qualifiedLocation = retainQualified ? identity.qualifiedLocation : std::string{};
                identity = { provider, ++_nativeAgentObservationGeneration, windowId, tabId, agentSessionId, observationLocation, !it->second.observationAdmitted, receiverGeneration, std::move(qualifiedSessionId), std::move(qualifiedLocation), it->second.paneCreatedAtMs, it->second.paneCreationSequence };
                it->second.observationAdmitted = true;
            }
            identity.locationConfirmed = !location.empty();
            it->second.observationOwnerGeneration = it->second.ownerGeneration;
            return identity;
        }
        return {};
    }

    void ContentManager::RetainQualifiedNativeAgentIdentity(
        const uint64_t contentId, const uint64_t modeEpoch, const std::string& sessionId, const std::string& location)
    {
        std::lock_guard lock{ _mutex };
        if (const auto it = _content.find(contentId);
            it != _content.end() && !it->second.agentHelper && modeEpoch != 0 &&
            it->second.observation.modeEpoch == modeEpoch &&
            it->second.observationOwnerGeneration == it->second.ownerGeneration)
        {
            _ConfirmNativeAgentOwner(it->second, it->second.observation.providerId, sessionId, location);
            it->second.observation.qualifiedSessionId = sessionId;
            it->second.observation.qualifiedLocation = location;
            it->second.observationOwnerGeneration = it->second.ownerGeneration;
        }
    }

    void ContentManager::ProjectNativeAgentAdvisoryHistory(
        const uint64_t contentId,
        const uint64_t modeEpoch,
        const uint64_t receiverGeneration,
        Json::Value key)
    {
        std::lock_guard lock{ _mutex };
        if (const auto it = _content.find(contentId);
            it != _content.end() && !it->second.agentHelper && modeEpoch != 0 &&
            it->second.observation.modeEpoch == modeEpoch &&
            it->second.observation.receiverGeneration == receiverGeneration &&
            it->second.observationOwnerGeneration == it->second.ownerGeneration)
        {
            it->second.observation.advisoryHistoryKey = std::move(key);
        }
    }

    void ContentManager::RemoveNativeAgentObservation(const uint64_t contentId)
    {
        std::lock_guard lock{ _mutex };
        if (const auto it = _content.find(contentId); it != _content.end())
        {
            _FenceReplacedNativeAgentProgress(it->second);
            it->second.observation = {};
        }
    }

    void ContentManager::RestartNativeAgentConnectionTracking(const uint64_t contentId, const ITerminalConnection& replacement)
    {
        _CheckThread();
        std::lock_guard lock{ _mutex };
        if (const auto it = _content.find(contentId); it != _content.end() && !it->second.agentHelper)
        {
            it->second.paneCreatedAtMs = static_cast<uint64_t>(std::chrono::duration_cast<std::chrono::milliseconds>(
                                                                   std::chrono::system_clock::now().time_since_epoch())
                                                                   .count());
            it->second.paneCreationSequence = ++_nativeAgentPaneCreationSequence;
            _FenceReplacedNativeAgentProgress(it->second);
            it->second.observation = {};
            it->second.observationAdmitted = false;
            it->second.completion = {};
            it->second.reportedAgentStatusPaneId.reset();
            it->second.parsedProgress.reset();
            it->second.lastConfirmedOwner = {};
            it->second.copilotResumeReceiver.reset();
            it->second.restoreConnection = replacement ? winrt::make_weak(replacement) : winrt::weak_ref<ITerminalConnection>{};
            it->second.agentRestoreState = {};
            if (_UsesNativeAgentFallback(it->second))
            {
                it->second.explicitNativeAgentProviderId = winrt::hstring{};
                _agentBindings.erase(contentId);
            }
        }
    }

    void ContentManager::SetNativeAgentSessionEventsEnabled(const bool enabled)
    {
        _CheckThread();
        std::lock_guard lock{ _mutex };
        if (_nativeAgentSessionEventsEnabled != enabled)
        {
            for (auto& [id, content] : _content)
            {
                _FenceReplacedNativeAgentProgress(content);
                content.observation = {};
                content.completion = {};
            }
        }
        _nativeAgentSessionEventsEnabled = enabled;
        if (!enabled)
        {
            std::erase_if(_agentBindings, [&](const auto& entry) {
                const auto content = _content.find(entry.first);
                return content == _content.end() || !content->second.agentHelper;
            });
        }
    }

    void ContentManager::MarkAgentHelper(const uint64_t contentId)
    {
        std::lock_guard lock{ _mutex };
        if (const auto content = _content.find(contentId); content != _content.end())
        {
            content->second.agentHelper = true;
        }
    }

    bool ContentManager::AcceptsAgentSessionEvents(const winrt::guid& paneId) const
    {
        std::lock_guard lock{ _mutex };
        for (const auto& [id, content] : _content)
        {
            const auto connection = content.core.Core().Connection();
            if (connection && connection.SessionId() == paneId)
            {
                return content.agentHelper ||
                       (_nativeAgentSessionEventsEnabled && !_UsesNativeAgentFallback(content));
            }
        }
        return _nativeAgentSessionEventsEnabled;
    }

    void ContentManager::UpdateAgentCompletion(
        const uint64_t contentId,
        const winrt::guid& paneId,
        const std::string_view sessionId,
        const std::string_view providerId,
        const std::string_view status,
        const bool focused)
    {
        _CheckThread();
        bool changed = false;
        {
            std::lock_guard lock{ _mutex };
            const auto it = _content.find(contentId);
            if (it == _content.end())
            {
                return;
            }
            const auto connection = it->second.core.Core().Connection();
            if (!connection || connection.SessionId() != paneId)
            {
                return;
            }
            // An unbound native Idle report is still provisional launch metadata.
            if (!sessionId.empty() || status != "Idle")
            {
                it->second.reportedAgentStatusPaneId = paneId;
            }
            changed = it->second.completion.Update(paneId, sessionId, providerId, status, focused);
        }
        if (changed)
        {
            AgentCompletionChanged.raise(paneId);
        }
    }

    bool ContentManager::HasReportedAgentStatus(const uint64_t contentId) const
    {
        std::lock_guard lock{ _mutex };
        if (const auto it = _content.find(contentId);
            it != _content.end() && it->second.reportedAgentStatusPaneId)
        {
            const auto connection = it->second.core.Core().Connection();
            return connection && connection.SessionId() == *it->second.reportedAgentStatusPaneId;
        }
        return false;
    }

    ContentManager::UnreadAgentCompletionKind ContentManager::UnreadAgentCompletion(const uint64_t contentId) const
    {
        std::lock_guard lock{ _mutex };
        if (const auto it = _content.find(contentId);
            it != _content.end() && it->second.completion.HasUnread())
        {
            const auto& completion = it->second.completion;
            const auto connection = it->second.core.Core().Connection();
            if (connection && connection.SessionId() == completion.paneId)
            {
                return completion.UnreadKind();
            }
        }
        return UnreadAgentCompletionKind::None;
    }

    bool ContentManager::HasUnreadAgentCompletion(
        const winrt::guid& paneId, const std::string_view sessionId, const std::string_view providerId) const
    {
        std::lock_guard lock{ _mutex };
        for (const auto& [id, content] : _content)
        {
            const auto& completion = content.completion;
            if (completion.HasUnread() && completion.paneId == paneId &&
                completion.sessionId == sessionId && completion.providerId == providerId)
            {
                const auto connection = content.core.Core().Connection();
                return connection && connection.SessionId() == paneId;
            }
        }
        return false;
    }

    void ContentManager::MarkAgentCompletionRead(const uint64_t contentId)
    {
        _CheckThread();
        std::optional<winrt::guid> changed;
        {
            std::lock_guard lock{ _mutex };
            if (const auto it = _content.find(contentId); it != _content.end() && it->second.completion.HasUnread())
            {
                it->second.completion.MarkRead();
                changed = it->second.completion.paneId;
            }
        }
        if (changed)
        {
            AgentCompletionChanged.raise(*changed);
        }
    }

    void ContentManager::ResetAgentCompletion(const uint64_t contentId)
    {
        _CheckThread();
        std::optional<winrt::guid> changed;
        {
            std::lock_guard lock{ _mutex };
            if (const auto it = _content.find(contentId); it != _content.end())
            {
                if (it->second.completion.unread)
                {
                    changed = it->second.completion.paneId;
                }
                it->second.completion = {};
            }
        }
        if (changed)
        {
            AgentCompletionChanged.raise(*changed);
        }
    }

    void ContentManager::UpdateKeepRunningTab(const winrt::TerminalApp::Tab& tab)
    {
        _CheckThread();
        std::erase_if(_keepRunningTabs, [](const auto& entry) {
            return !entry.second.get();
        });
        const auto impl = winrt::get_self<implementation::Tab>(tab);
        if (impl->KeepRunning() && impl->CanKeepRunning())
        {
            _keepRunningTabs.insert_or_assign(impl->StableId(), winrt::make_weak(tab));
        }
        else
        {
            const auto it = _keepRunningTabs.find(impl->StableId());
            if (it != _keepRunningTabs.end() && it->second.get() == tab)
            {
                _keepRunningTabs.erase(it);
            }
        }
        try
        {
            KeepRunningTabsChanged.raise(*this, nullptr);
        }
        CATCH_LOG()
    }

    bool ContentManager::IsPaneKeepRunning(const winrt::guid& paneId) const
    {
        _CheckThread();
        if (paneId == winrt::guid{})
        {
            return false;
        }
        for (const auto& [_, weakTab] : _keepRunningTabs)
        {
            if (const auto tab = weakTab.get())
            {
                const auto impl = winrt::get_self<implementation::Tab>(tab);
                if (const auto root = impl->GetRootPane();
                    impl->KeepRunning() && root && root->FindPaneBySessionId(paneId))
                {
                    return true;
                }
            }
        }
        return false;
    }

    void ContentManager::Detach(const Microsoft::Terminal::Control::TermControl& control)
    {
        const auto contentId{ control.ContentId() };
        if (const auto& content{ TryLookupCore(contentId) })
        {
            control.Detach();
        }
    }

    void ContentManager::_closedHandler(const winrt::Windows::Foundation::IInspectable& sender,
                                        const winrt::Windows::Foundation::IInspectable&)
    {
        if (const auto& content{ sender.try_as<winrt::Microsoft::Terminal::Control::ControlInteractivity>() })
        {
            const auto& contentId{ content.Id() };
            std::optional<NativeAgentObservationIdentity> retired;
            std::optional<winrt::guid> unreadPane;
            bool publishResumeDisposal = false;
            {
                std::lock_guard lock{ _mutex };
                if (const auto found = _content.find(contentId); found != _content.end())
                {
                    publishResumeDisposal = found->second.trackResumeDisposal;
                    if (_UsesNativeAgentFallback(found->second) && found->second.observation.modeEpoch != 0)
                    {
                        retired = found->second.observation;
                    }
                    if (found->second.completion.unread)
                    {
                        unreadPane = found->second.completion.paneId;
                    }
                }
                _content.erase(contentId);
            }
            // Interactivity.Close is the final content retirement; detaching or
            // rolling back a prepared control never raises it. Erasure above
            // consumes the registration before publishing outside the lock.
            if (publishResumeDisposal)
            {
                try
                {
                    Json::Value event;
                    event["type"] = "event";
                    event["method"] = "pane_disposed";
                    event["params"]["resume_content_id"] = Json::UInt64{ contentId };
                    event["params"]["receiver_generation"] = Json::UInt64{ SharedWta::Instance().MasterGeneration() };
                    Json::StreamWriterBuilder writer;
                    writer["indentation"] = "";
                    DetachedSessionEvent.raise(*this, winrt::to_hstring(Json::writeString(writer, event)));
                }
                CATCH_LOG()
            }
            if (retired)
            {
                Json::Value event;
                event["type"] = "event";
                event["method"] = "native_agent_observation";
                auto& params = event["params"];
                params["kind"] = "removed";
                params["pane_id"] = winrt::to_string(::Microsoft::Console::Utils::GuidToPlainString(content.Core().Connection().SessionId()));
                params["provider_id"] = winrt::to_string(retired->providerId);
                params["window_id"] = Json::UInt64{ retired->windowId };
                params["tab_id"] = retired->tabId;
                params["mode_epoch"] = Json::UInt64{ retired->modeEpoch };
                if (retired->receiverGeneration != 0)
                {
                    params["receiver_generation"] = Json::UInt64{ retired->receiverGeneration };
                }
                if (!retired->agentSessionId.empty())
                {
                    params["agent_session_id"] = retired->agentSessionId;
                    const auto& source = retired->location;
                    if (source == "Host")
                    {
                        params["location"] = "Host";
                    }
                    else if (source.starts_with("wsl:") && source.size() > 4)
                    {
                        params["location"]["Wsl"]["distro"] = source.substr(4);
                    }
                }
                Json::StreamWriterBuilder writer;
                writer["indentation"] = "";
                DetachedSessionEvent.raise(*this, winrt::to_hstring(Json::writeString(writer, event)));
            }
            LOG_HR_IF(E_ABORT, !_dispatcher.TryEnqueue([weak = get_weak(), contentId, unreadPane]() {
                if (const auto self = weak.get())
                {
                    self->_agentBindings.erase(contentId);
                    if (unreadPane)
                    {
                        self->AgentCompletionChanged.raise(*unreadPane);
                    }
                }
            }));
        }
    }

    void ContentManager::_CheckThread() const
    {
        THROW_HR_IF(RPC_E_WRONG_THREAD, !_dispatcher || !_dispatcher.HasThreadAccess());
    }

    winrt::hstring ContentManager::AgentSessionEvent(const uint64_t contentId)
    {
        _CheckThread();
        const auto it = _agentBindings.find(contentId);
        return it == _agentBindings.end() ? winrt::hstring{} : it->second.eventJson;
    }

    void ContentManager::OnPaneAgentSessionChanged(const winrt::hstring& eventJson)
    {
        _CheckThread();
        Json::Value event;
        Json::CharReaderBuilder reader;
        std::string errors;
        std::istringstream stream{ winrt::to_string(eventJson) };
        if (!Json::parseFromStream(reader, stream, &event, &errors) || !event["params"].isObject())
        {
            THROW_HR(E_INVALIDARG);
        }
        const auto& params = event["params"];
        const auto name = params.get("event", "").asString();
        const auto ended = name == "agent.session.end" || name == "agent.session.stopped";
        const auto started = name == "agent.session.start" || name == "agent.session.started";
        const auto prompt = name == "agent.prompt.submit";
        const auto unbound = name == "agent.session.unbind";
        if (!ended && !started && !prompt && !unbound)
        {
            return;
        }
        const auto& payload = params["payload"];
        const auto paneOwner = payload.isObject() ? payload.get("pane_owner", Json::Value{}) : Json::Value{};
        if (params.get("agent", params.get("cli_source", "")).asString() == "opencode" &&
            paneOwner.isBool() && !paneOwner.asBool())
        {
            return;
        }
        const auto paneId = params.get("pane_id", "").asString();
        if (paneId.empty())
        {
            return; // Unattributed hooks must never bind the focused pane.
        }
        const auto text = winrt::to_hstring(paneId);
        const winrt::guid sessionId = paneId.starts_with('{') ?
                                          ::Microsoft::Console::Utils::GuidFromString(text.c_str()) :
                                          ::Microsoft::Console::Utils::GuidFromPlainString(text.c_str());
        if (!AcceptsAgentSessionEvents(sessionId))
        {
            return;
        }
        const auto agentSessionId = winrt::to_hstring(params.get("agent_session_id", "").asString());
        const auto agent = winrt::to_hstring(params.get("agent", params.get("cli_source", "")).asString());
        if ((!ended || unbound) && (agentSessionId.empty() || std::wstring_view{ agentSessionId }.starts_with(L"sidekick-") || agent.empty()))
        {
            return;
        }

        uint64_t contentId{};
        {
            std::lock_guard lock{ _mutex };
            for (const auto& [id, content] : _content)
            {
                const auto connection = content.core.Core().Connection();
                if (connection && connection.SessionId() == sessionId)
                {
                    contentId = id;
                    break;
                }
            }
        }
        if (!contentId)
        {
            return;
        }
        auto& policy = _agentBindings[contentId];
        if (unbound)
        {
            if (agent == L"opencode" && policy.agent == agent && policy.agentSessionId == agentSessionId)
            {
                policy = {};
                ResetAgentCompletion(contentId);
            }
        }
        else if (ended)
        {
            if (agentSessionId.empty() || agentSessionId == policy.agentSessionId)
            {
                policy = {};
                ResetAgentCompletion(contentId);
            }
        }
        else if (!(prompt && agent == L"copilot" && !policy.agentSessionId.empty()))
        {
            policy.agentSessionId = agentSessionId;
            policy.eventJson = eventJson;
            policy.agent = agent;
            std::lock_guard lock{ _mutex };
            if (const auto content = _content.find(contentId);
                content != _content.end() && !content->second.nativeAgentProviderId.empty() &&
                !std::wstring_view{ content->second.nativeAgentProviderId }.starts_with(L"custom:"))
            {
                content->second.nativeAgentProviderId = agent;
            }
        }
    }

    KeptWindowGeometry ContentManager::CaptureKeptWindowGeometry(const winrt::TerminalApp::TerminalPage& owner)
    {
        _CheckThread();
        THROW_HR_IF(E_INVALIDARG, !owner);
        KeptWindowGeometry geometry;
        geometry.bounds = { 0, 0, static_cast<float>(owner.ActualWidth()), static_cast<float>(owner.ActualHeight()) };
        geometry.captureOrdinal = ++_keptGeometryCaptureOrdinal;
        const auto request = winrt::make<LaunchPositionRequest>();
        winrt::get_self<TerminalPage>(owner)->RequestLaunchPosition.raise(owner, request);
        const auto position = request.Position();
        if (position.X && position.Y)
        {
            geometry.position = position;
        }
        return geometry;
    }

    void ContentManager::KeepTab(const winrt::TerminalApp::TerminalPage& owner, const winrt::TerminalApp::Tab& tab, const KeptWindowGeometry* geometry)
    {
        _CheckThread();
        THROW_HR_IF(E_INVALIDARG, !owner || !tab);
        const auto impl = winrt::get_self<Tab>(tab);
        const winrt::guid id{ impl->StableId() };
        THROW_HR_IF(E_ILLEGAL_METHOD_CALL, !impl->KeepRunning() || _keptGroups.contains(id));
        const auto snapshot = geometry ? *geometry : CaptureKeptWindowGeometry(owner);
        _keptGroups.emplace(id, KeptGroup{ owner, tab, snapshot, false, SharedWta::Instance().AcquireKeepRunningLease() });
        _NotifyKeptSessionsChanged();
    }

    bool ContentManager::IsKeptContent(const uint64_t contentId)
    {
        _CheckThread();
        for (const auto& [id, group] : _keptGroups)
        {
            const auto root = winrt::get_self<Tab>(group.tab)->GetRootPane();
            if (root && root->WalkTree([&](const auto& pane) -> std::shared_ptr<Pane> {
                    const auto control = pane->GetTerminalControl();
                    return control && control.ContentId() == contentId ? pane : nullptr;
                }))
            {
                return true;
            }
        }
        return false;
    }

    bool ContentManager::HasKeptSessions()
    {
        _CheckThread();
        return !_keptGroups.empty();
    }

    winrt::guid ContentManager::KeptGroupForPane(const winrt::guid& sessionId)
    {
        _CheckThread();
        if (sessionId != winrt::guid{})
        {
            for (const auto& [id, group] : _keptGroups)
            {
                const auto root = winrt::get_self<Tab>(group.tab)->GetRootPane();
                if (root && root->FindPaneBySessionId(sessionId))
                {
                    return id;
                }
            }
        }
        return {};
    }

    winrt::Windows::Foundation::Collections::IMapView<winrt::guid, winrt::hstring> ContentManager::KeptGroups()
    {
        _CheckThread();
        auto result = winrt::single_threaded_map<winrt::guid, winrt::hstring>();
        for (const auto& [id, group] : _keptGroups)
        {
            if (!group.restoring)
            {
                result.Insert(id, group.tab.Title());
            }
        }
        return result.GetView();
    }

    winrt::Windows::Foundation::Collections::IVectorView<winrt::TerminalApp::TerminalPage> ContentManager::KeptPages()
    {
        _CheckThread();
        std::vector<winrt::TerminalApp::TerminalPage> pages;
        for (const auto& [id, group] : _keptGroups)
        {
            if (std::ranges::find(pages, group.owner) == pages.end())
            {
                pages.emplace_back(group.owner);
            }
        }
        return winrt::single_threaded_vector(std::move(pages)).GetView();
    }

    winrt::Windows::Foundation::Collections::IVectorView<winrt::TerminalApp::Tab> ContentManager::KeptTabs(const winrt::TerminalApp::TerminalPage& owner)
    {
        _CheckThread();
        std::vector<winrt::TerminalApp::Tab> tabs;
        for (const auto& [id, group] : _keptGroups)
        {
            if (group.owner == owner)
            {
                tabs.emplace_back(group.tab);
            }
        }
        return winrt::single_threaded_vector(std::move(tabs)).GetView();
    }

    winrt::TerminalApp::TerminalPage ContentManager::KeptGroupOwner(const winrt::guid& groupId)
    {
        _CheckThread();
        const auto it = _keptGroups.find(groupId);
        return it == _keptGroups.end() ? nullptr : it->second.owner;
    }

    void ContentManager::MarkKeptGroupSelectedOnWindowClose(const winrt::TerminalApp::TerminalPage& owner, const winrt::guid& groupId)
    {
        _CheckThread();
        const auto it = _keptGroups.find(groupId);
        if (it != _keptGroups.end() && it->second.owner == owner && !it->second.restoring)
        {
            it->second.selectedOnWindowClose = true;
        }
    }

    bool ContentManager::WasKeptGroupSelectedOnWindowClose(const winrt::guid& groupId)
    {
        _CheckThread();
        const auto it = _keptGroups.find(groupId);
        return it != _keptGroups.end() && !it->second.restoring && it->second.selectedOnWindowClose;
    }

    winrt::Windows::Foundation::Collections::IVectorView<winrt::TerminalApp::IPaneContent> ContentManager::KeptPanes()
    {
        _CheckThread();
        std::vector<winrt::TerminalApp::IPaneContent> panes;
        for (const auto& [id, group] : _keptGroups)
        {
            if (!group.restoring)
            {
                winrt::get_self<Tab>(group.tab)->GetRootPane()->WalkTree([&](const auto& pane) {
                    if (auto content = pane->GetContent())
                    {
                        panes.emplace_back(std::move(content));
                    }
                });
            }
        }
        return winrt::single_threaded_vector(std::move(panes)).GetView();
    }

    winrt::TerminalApp::Tab ContentManager::BeginReattachKeptGroup(const winrt::guid& groupId)
    {
        _CheckThread();
        const auto it = _keptGroups.find(groupId);
        THROW_HR_IF(E_INVALIDARG, it == _keptGroups.end());
        THROW_HR_IF(E_ILLEGAL_METHOD_CALL, it->second.restoring);
        it->second.restoring = true;
        return it->second.tab;
    }

    winrt::Windows::Foundation::Rect ContentManager::KeptGroupBounds(const winrt::guid& groupId)
    {
        _CheckThread();
        const auto it = _keptGroups.find(groupId);
        THROW_HR_IF(E_INVALIDARG, it == _keptGroups.end());
        return it->second.geometry.bounds;
    }

    winrt::TerminalApp::WindowRequestedArgs ContentManager::KeptWindowRequest(const winrt::Windows::Foundation::Collections::IVectorView<winrt::guid>& groups)
    {
        _CheckThread();
        THROW_HR_IF(E_INVALIDARG, !groups || groups.Size() == 0);
        winrt::Windows::Foundation::Rect bounds{};
        const KeptWindowGeometry* newestPosition{};
        winrt::guid newestGroup{};
        for (const auto& groupId : groups)
        {
            const auto it = _keptGroups.find(groupId);
            THROW_HR_IF(E_INVALIDARG, it == _keptGroups.end());
            THROW_HR_IF(E_ILLEGAL_METHOD_CALL, it->second.restoring);
            const auto& saved = it->second.geometry;
            bounds.Width = std::max(bounds.Width, saved.bounds.Width);
            bounds.Height = std::max(bounds.Height, saved.bounds.Height);
            if (saved.position &&
                (!newestPosition || saved.captureOrdinal > newestPosition->captureOrdinal ||
                 (saved.captureOrdinal == newestPosition->captureOrdinal && groupId < newestGroup)))
            {
                newestPosition = &saved;
                newestGroup = groupId;
            }
        }
        winrt::TerminalApp::WindowRequestedArgs request{ winrt::hstring{}, winrt::hstring{}, bounds };
        request.KeptGroupIds(winrt::single_threaded_vector<winrt::guid>(wil::to_vector(groups)));
        if (newestPosition)
        {
            request.KeptLaunchPosition(newestPosition->position);
        }
        return request;
    }

    void ContentManager::CompleteKeptGroupReattach(const winrt::guid& groupId, const bool committed)
    {
        _CheckThread();
        const auto it = _keptGroups.find(groupId);
        THROW_HR_IF(E_INVALIDARG, it == _keptGroups.end() || !it->second.restoring);
        if (committed)
        {
            auto lease = std::move(it->second.lease);
            _keptGroups.erase(it);
            // Allow queued hook events to drain and the restored tab's helper
            // to acquire its lease before the last master reference disappears.
            lease.Retire();
        }
        else
        {
            it->second.restoring = false;
        }
        _NotifyKeptSessionsChanged();
    }

    void ContentManager::NotifyPaneWindowChanged(const winrt::guid& paneId, const uint64_t windowId)
    {
        _CheckThread();
        PaneWindowChanged.raise(paneId, windowId);
    }

    void ContentManager::DiscardKeptGroup(const winrt::guid& groupId)
    {
        _CheckThread();
        const auto it = _keptGroups.find(groupId);
        THROW_HR_IF(E_INVALIDARG, it == _keptGroups.end());
        THROW_HR_IF(E_ILLEGAL_METHOD_CALL, it->second.restoring);
        it->second.restoring = true;
        const auto owner = it->second.owner;
        const auto tab = it->second.tab;
        try
        {
            const auto page = winrt::get_self<TerminalPage>(owner);
            const auto impl = winrt::get_self<Tab>(tab);
            page->_NotifyPanesClosing(impl->GetRootPane());
            page->_NotifyAgentTabClosed(impl->StableId());
        }
        CATCH_LOG()
        auto group = std::move(_keptGroups.at(groupId));
        _keptGroups.erase(groupId);
        _keepRunningTabs.erase(winrt::get_self<Tab>(group.tab)->StableId());
        const auto notify = wil::scope_exit([&]() noexcept {
            group.lease.Retire();
            _NotifyKeptSessionsChanged();
        });
        group.tab.Shutdown();
    }

    void ContentManager::DiscardAllKeptGroups()
    {
        // Closing a tab can synchronously change other groups. Snapshot the IDs
        // and recheck ownership so restored or claimed tabs are never closed.
        for (const auto& group : KeptGroups())
        {
            try
            {
                const auto id = group.Key();
                const auto it = _keptGroups.find(id);
                if (it != _keptGroups.end() && !it->second.restoring)
                {
                    DiscardKeptGroup(id);
                }
            }
            CATCH_LOG()
        }
    }

    void ContentManager::_NotifyKeptSessionsChanged() noexcept
    {
        try
        {
            KeptSessionsChanged.raise(*this, nullptr);
        }
        CATCH_LOG()
        try
        {
            KeepRunningTabsChanged.raise(*this, nullptr);
        }
        CATCH_LOG()
    }
}
