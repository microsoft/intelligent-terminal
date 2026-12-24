/*++
Copyright (c) Microsoft Corporation
Licensed under the MIT license.

Class Name:
- ContentManager.h

Abstract:
- This is a helper class for tracking all of the terminal "content" instances of
  the Terminal. These are all the ControlInteractivity & ControlCore's of each
  of our TermControls. These are each assigned a GUID on creation, and stored in
  a map for later lookup.
- This is used to enable moving panes between windows. TermControl's are not
  thread-agile, so they cannot be reused on other threads. However, the content
  is. This helper, which exists as a singleton across all the threads in the
  Terminal app, allows each thread to create content, assign it to a
  TermControl, detach it from that control, and reattach to new controls on
  other threads.
- When you want to create a new TermControl, call CreateCore to instantiate a
  new content with a GUID for later reparenting.
- Detach can be used to temporarily remove a content from its hosted
  TermControl. After detaching, you can still use LookupCore &
  TermControl::AttachContent to re-attach to the content.
--*/
#pragma once

#include <mutex>
#include <string_view>
#include <json/json.h>
#include "ContentManager.g.h"
#include "SharedWta.h"
#include "../inc/CopilotResumeReport.h"

#include <inc/cppwinrt_utils.h>
namespace winrt::TerminalApp::implementation
{
    struct KeptWindowGeometry
    {
        winrt::Windows::Foundation::Rect bounds{};
        winrt::Windows::Foundation::IReference<winrt::Microsoft::Terminal::Settings::Model::LaunchPosition> position{ nullptr };
        uint64_t captureOrdinal{};
    };

    struct ContentManager : ContentManagerT<ContentManager>
    {
    public:
        ContentManager() = default;
        Microsoft::Terminal::Control::ControlInteractivity CreateCore(const Microsoft::Terminal::Control::IControlSettings& settings,
                                                                      const Microsoft::Terminal::Control::IControlAppearance& unfocusedAppearance,
                                                                      const Microsoft::Terminal::TerminalConnection::ITerminalConnection& connection);
        Microsoft::Terminal::Control::ControlInteractivity TryLookupCore(uint64_t id);
        Microsoft::Terminal::Control::ControlInteractivity CreateAgentCliCore(const Microsoft::Terminal::Control::IControlSettings& settings,
                                                                              const Microsoft::Terminal::Control::IControlAppearance& unfocusedAppearance,
                                                                              const Microsoft::Terminal::TerminalConnection::ITerminalConnection& connection,
                                                                              const winrt::hstring& providerId,
                                                                              const std::string& nativeAgentLaunchLocation = {});
        winrt::hstring NativeAgentProviderId(uint64_t contentId) const;
        bool TrackResumeDisposal(uint64_t contentId);
        winrt::hstring NativeAgentProviderIdForPane(const winrt::guid& paneId) const;
        bool UsesNativeAgentFallback(uint64_t contentId) const;
        void RegisterCopilotResumeReports(const Microsoft::Terminal::TerminalConnection::ITerminalConnection& connection, const winrt::hstring& providerId, std::string token);
        void ReceiveCopilotResumeReport(uint64_t contentId, const Microsoft::Terminal::TerminalConnection::ITerminalConnection& connection, std::string_view report);
        struct NativeAgentRestoreState
        {
            enum class Kind
            {
                Unknown,
                Exact,
                Withdrawn
            } kind{ Kind::Unknown };
            std::wstring sessionId;
            std::wstring cwd;
            winrt::hstring providerId;
        };
        NativeAgentRestoreState AgentRestoreStateForContent(uint64_t contentId) const;
        struct NativeAgentObservationIdentity
        {
            winrt::hstring providerId;
            uint64_t modeEpoch{ 0 };
            uint64_t windowId{ 0 };
            std::string tabId;
            std::string agentSessionId;
            std::string location;
            bool initialAdmission{ false };
            uint64_t receiverGeneration{ 0 };
            std::string qualifiedSessionId;
            std::string qualifiedLocation;
            uint64_t paneCreatedAtMs{ 0 };
            uint64_t paneCreationSequence{ 0 };
            bool locationConfirmed{ false };
            uint64_t publishedProgramRevision{ 0 };
            uint64_t retiredProgramRevision{ 0 };
            std::optional<uint64_t> programBadgeCandidate;
            std::optional<bool> programBadgeApproved;
            std::optional<uint64_t> retiredPendingBadgeCandidate;
            // Full WTA history key. Advisory UI projection only: never an owner,
            // replay receipt, or provider-issued exact restore identity.
            Json::Value advisoryHistoryKey;
        };
        void SetExplicitNativeAgentProvider(uint64_t contentId, const winrt::hstring& providerId);
        bool RefineNativeAgentLaunchLocation(uint64_t contentId, const winrt::hstring& providerId, const std::string& location);
        std::optional<NativeAgentObservationIdentity> NativeAgentObservationForContent(uint64_t contentId) const;
        void RecordNativeAgentProgramPublication(uint64_t contentId, uint64_t modeEpoch, std::optional<uint64_t> revision);
        bool MatchesNativeAgentProgramAuthority(uint64_t contentId, uint64_t modeEpoch, uint64_t receiverGeneration, uint64_t sinceRevision) const;
        bool BeginProgramBadgeCandidate(uint64_t contentId, uint64_t modeEpoch, uint64_t revision);
        void ResolveProgramBadgeCandidate(uint64_t contentId, const NativeAgentObservationIdentity& expected, uint64_t revision, bool approved, bool active);
        uint64_t NativeAgentProgressReceipt(uint64_t contentId) const;
        bool ClaimNativeAgentProgressReceipt(uint64_t contentId, uint64_t receipt);
        void RetireNativeAgentBadge(uint64_t contentId, uint64_t modeEpoch, uint64_t promptProgressReceipt);
        bool SuppressesNativeAgentLegacyBadge(uint64_t contentId, uint64_t receiverGeneration, bool includeRetiredProgress = true) const;
        bool SuppressesNativeAgentLegacyPercent(uint64_t contentId) const;
        bool HasPendingProgramBadgeCandidate(uint64_t contentId, uint64_t receiverGeneration, uint64_t modeEpoch, uint64_t revision) const;
        uint64_t NativeAgentOwnerGenerationForContent(uint64_t contentId) const;
        void ConfirmNativeAgentOwner(uint64_t contentId, const winrt::hstring& providerId, const std::string& sessionId, const std::string& location);
        std::optional<NativeAgentObservationIdentity> RecordNativeAgentProgress(uint64_t contentId, const winrt::guid& paneId, uint64_t progressState, uint64_t ownerGeneration, uint64_t* receipt = nullptr, bool replacesPercent = false);
        std::optional<uint64_t> NativeAgentProgressForContent(uint64_t contentId) const;
        NativeAgentObservationIdentity AdmitNativeAgentObservation(uint64_t contentId, uint64_t windowId, const std::string& tabId, const std::string& agentSessionId, const std::string& location, bool reset, uint64_t receiverGeneration = 0, const winrt::hstring& hookProviderId = {});
        void RetainQualifiedNativeAgentIdentity(uint64_t contentId, uint64_t modeEpoch, const std::string& sessionId, const std::string& location);
        void ProjectNativeAgentAdvisoryHistory(uint64_t contentId, uint64_t modeEpoch, uint64_t receiverGeneration, Json::Value key);
        void RemoveNativeAgentObservation(uint64_t contentId);
        void RestartNativeAgentConnectionTracking(uint64_t contentId, const Microsoft::Terminal::TerminalConnection::ITerminalConnection& replacement = nullptr);
        void SetNativeAgentSessionEventsEnabled(bool enabled);
        void MarkAgentHelper(uint64_t contentId);
        bool AcceptsAgentSessionEvents(const winrt::guid& paneId) const;
        enum class UnreadAgentCompletionKind
        {
            None,
            Complete,
            Attention,
        };
        struct AgentCompletionState
        {
            winrt::guid paneId{};
            std::string sessionId;
            std::string providerId;
            bool wasActive{ false };
            bool unread{ false };
            bool wasAttention{ false };
            bool Update(const winrt::guid& pane, const std::string_view session, const std::string_view provider, const std::string_view status, const bool focused)
            {
                const auto previousKind = UnreadKind();
                const auto identityChanged = paneId != pane || sessionId != session || providerId != provider;
                if (identityChanged)
                {
                    *this = { pane, std::string{ session }, std::string{ provider } };
                }
                const auto attention = status == "Attention";
                const auto newAttention = attention && !wasAttention;
                unread = !focused && ((attention && (unread || newAttention)) ||
                                      (status == "Idle" && (unread || wasActive)));
                wasActive = status == "Working" || status == "Attention";
                wasAttention = attention;
                return previousKind != UnreadKind();
            }
            bool HasUnread() const noexcept
            {
                return unread;
            }
            void MarkRead() noexcept
            {
                unread = false;
            }
            UnreadAgentCompletionKind UnreadKind() const noexcept
            {
                return !HasUnread() ? UnreadAgentCompletionKind::None :
                       wasAttention  ? UnreadAgentCompletionKind::Attention :
                                       UnreadAgentCompletionKind::Complete;
            }
        };
        void UpdateAgentCompletion(uint64_t contentId, const winrt::guid& paneId, std::string_view sessionId, std::string_view providerId, std::string_view status, bool focused);
        bool HasReportedAgentStatus(uint64_t contentId) const;
        UnreadAgentCompletionKind UnreadAgentCompletion(uint64_t contentId) const;
        bool HasUnreadAgentCompletion(const winrt::guid& paneId, std::string_view sessionId, std::string_view providerId) const;
        void MarkAgentCompletionRead(uint64_t contentId);
        void ResetAgentCompletion(uint64_t contentId);

        void Detach(const Microsoft::Terminal::Control::TermControl& control);

        void OnPaneAgentSessionChanged(const winrt::hstring& eventJson);
        winrt::hstring AgentSessionEvent(uint64_t contentId);
        void UpdateKeepRunningTab(const winrt::TerminalApp::Tab& tab);
        bool IsPaneKeepRunning(const winrt::guid& paneId) const;
        KeptWindowGeometry CaptureKeptWindowGeometry(const winrt::TerminalApp::TerminalPage& owner);
        void KeepTab(const winrt::TerminalApp::TerminalPage& owner, const winrt::TerminalApp::Tab& tab, const KeptWindowGeometry* geometry = nullptr);
        bool HasKeptSessions();
        bool IsKeptContent(uint64_t contentId);
        winrt::guid KeptGroupForPane(const winrt::guid& sessionId);
        winrt::Windows::Foundation::Collections::IMapView<winrt::guid, winrt::hstring> KeptGroups();
        winrt::Windows::Foundation::Collections::IVectorView<winrt::TerminalApp::TerminalPage> KeptPages();
        winrt::Windows::Foundation::Collections::IVectorView<winrt::TerminalApp::Tab> KeptTabs(const winrt::TerminalApp::TerminalPage& owner);
        winrt::TerminalApp::TerminalPage KeptGroupOwner(const winrt::guid& groupId);
        void MarkKeptGroupSelectedOnWindowClose(const winrt::TerminalApp::TerminalPage& owner, const winrt::guid& groupId);
        bool WasKeptGroupSelectedOnWindowClose(const winrt::guid& groupId);
        winrt::Windows::Foundation::Rect KeptGroupBounds(const winrt::guid& groupId);
        winrt::TerminalApp::WindowRequestedArgs KeptWindowRequest(const winrt::Windows::Foundation::Collections::IVectorView<winrt::guid>& groups);
        winrt::TerminalApp::Tab BeginReattachKeptGroup(const winrt::guid& groupId);
        void CompleteKeptGroupReattach(const winrt::guid& groupId, bool committed);
        void NotifyPaneWindowChanged(const winrt::guid& paneId, uint64_t windowId);
        void DiscardKeptGroup(const winrt::guid& groupId);
        void DiscardAllKeptGroups();
        winrt::Windows::Foundation::Collections::IVectorView<winrt::TerminalApp::IPaneContent> KeptPanes();

        til::typed_event<winrt::TerminalApp::ContentManager, winrt::Windows::Foundation::IInspectable> KeptSessionsChanged;
        til::typed_event<winrt::TerminalApp::ContentManager, winrt::Windows::Foundation::IInspectable> KeepRunningTabsChanged;
        til::typed_event<winrt::TerminalApp::ContentManager, winrt::hstring> DetachedSessionEvent;
        til::event<winrt::delegate<winrt::guid, uint64_t>> PaneWindowChanged;
        til::event<winrt::delegate<winrt::guid>> AgentCompletionChanged;

    private:
        mutable std::mutex _mutex;
        struct CopilotResumeRegistration
        {
            winrt::weak_ref<Microsoft::Terminal::TerminalConnection::ITerminalConnection> connection;
            ::Microsoft::Terminal::CopilotResume::Receiver receiver;
            winrt::hstring providerId;
        };
        // Launch initialization precedes content creation. These pending entries
        // contain validators only and are consumed by the matching connection.
        std::unordered_map<winrt::guid, CopilotResumeRegistration> _pendingCopilotResumeReceivers;
        struct TerminalContent
        {
            Microsoft::Terminal::Control::ControlInteractivity core;
            winrt::hstring nativeAgentProviderId;
            uint64_t paneCreatedAtMs;
            uint64_t paneCreationSequence;
            std::string nativeAgentLaunchLocation;
            winrt::hstring explicitNativeAgentProviderId;
            NativeAgentObservationIdentity observation;
            bool observationAdmitted{ false };
            bool agentHelper{ false };
            bool trackResumeDisposal{ false };
            AgentCompletionState completion;
            std::optional<winrt::guid> reportedAgentStatusPaneId;
            std::optional<std::pair<winrt::guid, uint64_t>> parsedProgress;
            uint64_t progressReceipt{ 0 };
            uint64_t publishedProgressReceipt{ 0 };
            uint64_t progressValueReceipt{ 0 };
            std::optional<uint64_t> retiredProgressReceipt;
            std::optional<uint64_t> pendingRetiredProgressReceipt;
            std::optional<uint64_t> LegacyProgressFence() const noexcept
            {
                return std::max(retiredProgressReceipt, pendingRetiredProgressReceipt);
            }
            struct ConfirmedOwner
            {
                winrt::hstring providerId;
                std::string sessionId;
                std::string location;
            } lastConfirmedOwner;
            uint64_t ownerGeneration{ 0 };
            std::optional<uint64_t> observationOwnerGeneration;
            std::optional<CopilotResumeRegistration> copilotResumeReceiver;
            winrt::weak_ref<Microsoft::Terminal::TerminalConnection::ITerminalConnection> restoreConnection;
            NativeAgentRestoreState agentRestoreState;
        };
        static void _FenceReplacedNativeAgentProgress(TerminalContent& content);
        static void _ConfirmNativeAgentOwner(TerminalContent& content, const winrt::hstring& providerId, const std::string& sessionId, const std::string& location);
        bool _UsesNativeAgentFallback(const TerminalContent& content) const noexcept;
        std::unordered_map<uint64_t, TerminalContent> _content;
        bool _nativeAgentSessionEventsEnabled{ true };
        uint64_t _nativeAgentObservationGeneration{ 0 };
        uint64_t _nativeAgentPaneCreationSequence{ 0 };

        struct AgentBinding
        {
            winrt::hstring agentSessionId;
            winrt::hstring eventJson;
            winrt::hstring agent;
        };
        struct KeptGroup
        {
            winrt::TerminalApp::TerminalPage owner{ nullptr };
            winrt::TerminalApp::Tab tab{ nullptr };
            KeptWindowGeometry geometry;
            bool restoring{ false };
            SharedWtaLease lease;
            bool selectedOnWindowClose{ false };
        };
        // All windows share this dispatcher. Retaining the tab and its event owner
        // preserves the live pane tree, helper lifetime and background protocol routing.
        winrt::Windows::System::DispatcherQueue _dispatcher{ winrt::Windows::System::DispatcherQueue::GetForCurrentThread() };
        std::unordered_map<uint64_t, AgentBinding> _agentBindings;
        std::unordered_map<winrt::guid, KeptGroup> _keptGroups;
        uint64_t _keptGeometryCaptureOrdinal{};
        // Only kept groups own retention; the sidebar index must not keep tabs alive.
        std::unordered_map<winrt::hstring, winrt::weak_ref<winrt::TerminalApp::Tab>> _keepRunningTabs;
        void _CheckThread() const;
        void _NotifyKeptSessionsChanged() noexcept;

        void _closedHandler(const winrt::Windows::Foundation::IInspectable& sender,
                            const winrt::Windows::Foundation::IInspectable& e);
    };
}
