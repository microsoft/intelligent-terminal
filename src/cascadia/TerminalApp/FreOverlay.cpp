// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#include "pch.h"
#include "FreOverlay.h"
#include "FreAgentEntry.g.cpp"
#include "FreOverlay.g.cpp"

#include "../inc/AgentRegistry.h"
#include "../inc/AgentAvailability.h"
#include "../inc/WtaProcess.h"
#include "../inc/ShellIntegration.h"
#include "../inc/RtlHelper.h"
#include "AgentPaneLog.h"
#include "FreLayoutMetrics.h"
#include "ShellIntegrationSweep.h"
#include "WindowsPackageManagerFactory.h"

#include <ScopedResourceLoader.h>
#include <winrt/Windows.Storage.h>
#include <winrt/Windows.UI.Xaml.Documents.h>
#include <limits>

using namespace winrt::Windows::Foundation;
using namespace winrt::Windows::UI::Xaml;
using namespace winrt::Windows::UI::Xaml::Controls;
using namespace winrt::Windows::UI::Xaml::Documents;
using winrt::Microsoft::Terminal::Settings::Model::FirstWindowPreference;
namespace Automation = winrt::Windows::UI::Xaml::Automation;

namespace winrt::TerminalApp::implementation
{
    FreOverlay::FreOverlay()
    {
        InitializeComponent();

        ActualThemeChanged([weak = get_weak()](const auto&, const auto&) {
            if (const auto self = weak.get())
            {
                self->_UpdateIllustrationTheme();
            }
        });
        _UpdateIllustrationTheme();

        SavingStatusText().Text(RS_(L"FreOverlay_SettingUp"));
        ErrorDetectionProgressText().Text(RS_(L"FreOverlay_TurningOnErrorDetection"));
        SessionsProgressText().Text(RS_(L"FreOverlay_TurningOnSessions"));
    }

    void FreOverlay::_UpdateIllustrationTheme()
    {
        // Keep FRE chrome dark; only screenshots follow the surrounding app theme.
        const auto theme = ActualTheme();
        SidebarImage().RequestedTheme(theme);
        AutofixImage().RequestedTheme(theme);
    }

    void FreOverlay::_OnRootGridSizeChanged(
        const IInspectable& /*sender*/,
        const SizeChangedEventArgs& args)
    {
        _UpdateWelcomeLayout(args.NewSize());
    }

    void FreOverlay::_UpdateWelcomeLayout(const Size& viewport)
    {
        if (viewport.Width <= 0)
        {
            return;
        }

        const auto layout = ResolveFreWelcomeLayout(viewport.Width, viewport.Height);
        WelcomeCardsGrid().Width(layout.cardsWidth);
        Grid::SetColumn(AutofixCard(), layout.autofixCardColumn);
        Grid::SetColumn(SidebarCard(), layout.sidebarCardColumn);
        AutofixCard().Width(layout.cardWidth);
        SidebarCard().Width(layout.cardWidth);
        SidebarCard().MinHeight(layout.cardMinHeight);
        AutofixCard().MinHeight(layout.cardMinHeight);
        if (const auto frame = FindName(L"SidebarImageFrame").try_as<Border>())
        {
            frame.Height(layout.cardImageHeight);
        }
        if (const auto frame = FindName(L"AutofixImageFrame").try_as<Border>())
        {
            frame.Height(layout.cardImageHeight);
        }
        WelcomeContentScroller().VerticalScrollBarVisibility(ScrollBarVisibility::Auto);

        if (!_welcomeCardCornerRadius && viewport.Height > 0)
        {
            _welcomeCardCornerRadius = ResolveFreCardCornerRadius(viewport.Width, viewport.Height);
        }
        if (_welcomeCardCornerRadius)
        {
            const auto radius = *_welcomeCardCornerRadius;
            const winrt::Windows::UI::Xaml::CornerRadius cardRadius{ radius, radius, radius, radius };
            const winrt::Windows::UI::Xaml::CornerRadius imageRadius{ radius, radius, 0.0, 0.0 };
            SidebarCard().CornerRadius(cardRadius);
            AutofixCard().CornerRadius(cardRadius);
            if (const auto frame = FindName(L"SidebarImageFrame").try_as<Border>())
            {
                frame.CornerRadius(imageRadius);
            }
            if (const auto frame = FindName(L"AutofixImageFrame").try_as<Border>())
            {
                frame.CornerRadius(imageRadius);
            }
        }
    }

    void FreOverlay::_BeginProgressAttempt(const winrt::hstring& agentId)
    {
        if (_firstRun)
        {
            ++_firstRun->saves;
        }
        _agentPaneLog("[FRE] Progress: attempt=started");

        SavingStatusText().Text(RS_(L"FreOverlay_SettingUp"));
        ErrorDetectionProgressText().Text(RS_(L"FreOverlay_TurningOnErrorDetection"));
        SessionsProgressText().Text(RS_(L"FreOverlay_TurningOnSessions"));

        winrt::hstring agentName;
        namespace Reg = ::Microsoft::Terminal::Settings::Model::AgentRegistry;
        for (const auto& agent : Reg::FilteredAcpAgents())
        {
            if (agent.id == agentId)
            {
                agentName = winrt::hstring{ agent.displayName };
                break;
            }
        }

        if (agentName.empty())
        {
            AgentProgressText().Text(RS_(L"FreOverlay_HookingUpAgentFallback"));
        }
        else
        {
            try
            {
                AgentProgressText().Text(winrt::hstring{ fmt::format(
                    fmt::runtime(std::wstring{ RS_(L"FreOverlay_HookingUpAgent") }),
                    std::wstring_view{ agentName }) });
            }
            catch (const fmt::format_error&)
            {
                LOG_CAUGHT_EXCEPTION();
                AgentProgressText().Text(RS_(L"FreOverlay_HookingUpAgentFallback"));
            }
        }

        const std::array rows{
            SetupProgressRow(),
            AgentProgressRow(),
            ErrorDetectionProgressRow(),
            SessionsProgressRow(),
        };
        const std::array icons{
            SetupProgressIcon(),
            AgentProgressIcon(),
            ErrorDetectionProgressIcon(),
            SessionsProgressIcon(),
        };
        for (const auto& row : rows)
        {
            row.Visibility(Visibility::Collapsed);
            Automation::AutomationProperties::SetName(row, {});
        }
        for (const auto& icon : icons)
        {
            icon.Visibility(Visibility::Collapsed);
            icon.Glyph({});
        }

        Grid::SetRow(SavingProgressRing(), static_cast<int32_t>(ProgressStep::Setup));
        Automation::AutomationProperties::SetName(SavingProgressRing(), SavingStatusText().Text());
    }

    void FreOverlay::_BeginProgressStep(const ProgressStep step)
    {
        if (_firstRun)
        {
            switch (step)
            {
            case ProgressStep::Setup: _firstRun->phase = FirstRun::Phase::Saving; break;
            case ProgressStep::Agent: _firstRun->phase = FirstRun::Phase::AgentSetup; break;
            case ProgressStep::ErrorDetection: _firstRun->phase = FirstRun::Phase::ShellIntegration; break;
            case ProgressStep::Sessions: _firstRun->phase = FirstRun::Phase::Hooks; break;
            }
        }
        FrameworkElement row{ nullptr };
        TextBlock text{ nullptr };
        FontIcon icon{ nullptr };
        std::string_view stepName;

        switch (step)
        {
        case ProgressStep::Setup:
            row = SetupProgressRow();
            text = SavingStatusText();
            icon = SetupProgressIcon();
            stepName = "setup";
            break;
        case ProgressStep::Agent:
            row = AgentProgressRow();
            text = AgentProgressText();
            icon = AgentProgressIcon();
            stepName = "agent";
            break;
        case ProgressStep::ErrorDetection:
            row = ErrorDetectionProgressRow();
            text = ErrorDetectionProgressText();
            icon = ErrorDetectionProgressIcon();
            stepName = "error-detection";
            break;
        case ProgressStep::Sessions:
            row = SessionsProgressRow();
            text = SessionsProgressText();
            icon = SessionsProgressIcon();
            stepName = "sessions";
            break;
        }

        if (!row || !text || !icon)
        {
            return;
        }

        icon.Visibility(Visibility::Collapsed);
        row.Visibility(Visibility::Visible);
        Grid::SetRow(SavingProgressRing(), static_cast<int32_t>(step));
        Automation::AutomationProperties::SetName(SavingProgressRing(), text.Text());
        _agentPaneLog("[FRE] Progress: " + std::string{ stepName } + "=running");

        if (step != ProgressStep::Setup)
        {
            if (auto peer = Automation::Peers::FrameworkElementAutomationPeer::FromElement(SaveButton()))
            {
                peer.RaiseNotificationEvent(
                    Automation::Peers::AutomationNotificationKind::Other,
                    Automation::Peers::AutomationNotificationProcessing::MostRecent,
                    text.Text(),
                    L"FreProgressStepAnnouncement");
            }
        }
    }

    void FreOverlay::_FinishProgressStep(const ProgressStep step, const ProgressResult result)
    {
        FrameworkElement row{ nullptr };
        TextBlock text{ nullptr };
        FontIcon icon{ nullptr };
        std::string_view stepName;

        switch (step)
        {
        case ProgressStep::Setup:
            row = SetupProgressRow();
            text = SavingStatusText();
            icon = SetupProgressIcon();
            stepName = "setup";
            break;
        case ProgressStep::Agent:
            row = AgentProgressRow();
            text = AgentProgressText();
            icon = AgentProgressIcon();
            stepName = "agent";
            break;
        case ProgressStep::ErrorDetection:
            row = ErrorDetectionProgressRow();
            text = ErrorDetectionProgressText();
            icon = ErrorDetectionProgressIcon();
            stepName = "error-detection";
            break;
        case ProgressStep::Sessions:
            row = SessionsProgressRow();
            text = SessionsProgressText();
            icon = SessionsProgressIcon();
            stepName = "sessions";
            break;
        }

        if (!row || !text || !icon)
        {
            return;
        }

        winrt::hstring resultText;
        std::string_view resultName;
        switch (result)
        {
        case ProgressResult::Completed:
            icon.Glyph(L"\xE73E");
            resultText = RS_(L"FreOverlay_ProgressCompleted");
            resultName = "completed";
            break;
        case ProgressResult::Warning:
            icon.Glyph(L"\xE7BA");
            resultText = RS_(L"FreOverlay_ProgressWarning");
            resultName = "warning";
            break;
        case ProgressResult::Failed:
            icon.Glyph(L"\xE711");
            resultText = RS_(L"FreOverlay_ProgressFailed");
            resultName = "failed";
            break;
        }

        icon.Visibility(Visibility::Visible);
        _agentPaneLog("[FRE] Progress: " + std::string{ stepName } + "=" + std::string{ resultName });
        winrt::hstring accessibleStatus{ text.Text() };
        try
        {
            accessibleStatus = winrt::hstring{ fmt::format(
                fmt::runtime(std::wstring{ RS_(L"FreOverlay_ProgressAccessibleStatus") }),
                std::wstring_view{ text.Text() },
                std::wstring_view{ resultText }) };
        }
        catch (const fmt::format_error&)
        {
            LOG_CAUGHT_EXCEPTION();
        }
        Automation::AutomationProperties::SetName(row, accessibleStatus);

        // A warning is non-blocking, so the overlay may close immediately if
        // there is no later step. Announce it without delaying completion.
        if (result == ProgressResult::Warning)
        {
            if (auto peer = Automation::Peers::FrameworkElementAutomationPeer::FromElement(SaveButton()))
            {
                peer.RaiseNotificationEvent(
                    Automation::Peers::AutomationNotificationKind::Other,
                    Automation::Peers::AutomationNotificationProcessing::ImportantMostRecent,
                    accessibleStatus,
                    L"FreProgressWarningAnnouncement");
            }
        }
    }

    // ── Detection helpers ───────────────────────────────────────────────

    // Detect whether winget itself is available on PATH. When winget is
    // missing (e.g. App Installer not installed, or stripped on LTSC/Server
    // SKUs) the Copilot/Node bootstrap calls would fail with a generic
    // "install failed" error that wrongly points at the package; surface a
    // dedicated message that links to the winget setup docs instead.
    bool FreOverlay::_IsWingetInstalled()
    {
        wchar_t buf[MAX_PATH];
        return SearchPathW(nullptr, L"winget", L".exe", MAX_PATH, buf, nullptr) > 0;
    }

    // ── Agent ComboBox ──────────────────────────────────────────────────

    // Rebuild the agent dropdown from the GPO-filtered registry and the cached
    // probe result. Unknown availability deliberately produces only a minimal
    // policy-safe fallback list and never claims installation state.
    void FreOverlay::_PopulateAgentComboBox(const bool preserveCurrentSelection)
    {
        if (!_settings)
            return;

        namespace Reg = ::Microsoft::Terminal::Settings::Model::AgentRegistry;
        const auto& globals = _settings.GlobalSettings();

        // Keep the user's current selection across a rebuild: prefer the live
        // ComboBox selection, falling back to the effective settings value the
        // first time (when nothing is selected yet).
        winrt::hstring selectedId;
        if (preserveCurrentSelection)
        {
            if (const auto selected = AgentComboBox().SelectedItem())
            {
                if (const auto entry = selected.try_as<winrt::TerminalApp::FreAgentEntry>())
                {
                    selectedId = entry.Id();
                }
            }
        }
        if (selectedId.empty())
        {
            selectedId = globals.EffectiveAcpAgent();
        }

        const auto allowedAgents = Reg::FilteredAcpAgents();
        const auto candidates = ::Microsoft::Terminal::AgentAvailability::BuildFreAgentCandidates(
            allowedAgents,
            _hostAgentSnapshot,
            selectedId,
            globals.EffectiveAcpAgent());

        _updatingAgentComboBox = true;
        const auto resetUpdating = wil::scope_exit([&]() {
            _updatingAgentComboBox = false;
        });
        auto items = AgentComboBox().Items();
        items.Clear();
        int32_t selectedIndex = 0;
        int32_t idx = 0;

        for (const auto& a : candidates)
        {
            const ::Microsoft::Terminal::AgentAvailability::HostAgentAvailability* status = nullptr;
            if (_hostAgentSnapshot)
            {
                status = ::Microsoft::Terminal::AgentAvailability::FindHostAgentAvailability(
                    *_hostAgentSnapshot,
                    a.id);
            }
            const bool statusKnown = status != nullptr;
            const bool launchReady = statusKnown && status->launchReady;
            const bool isCopilot = Reg::AgentIdEquals(a.id, L"copilot");

            auto entry = winrt::make<FreAgentEntry>();
            entry.Id(winrt::hstring{ a.id });

            if (launchReady)
            {
                entry.DisplayLabel(winrt::hstring{ std::wstring(a.displayName) + std::wstring(RS_(L"FreOverlay_AgentStatusInstalled")) });
            }
            else if (statusKnown && isCopilot)
            {
                entry.DisplayLabel(winrt::hstring{ std::wstring(a.displayName) + std::wstring(RS_(L"FreOverlay_AgentStatusSetupRequired")) });
            }
            else
            {
                entry.DisplayLabel(winrt::hstring{ a.displayName });
            }

            items.Append(entry);

            if (Reg::AgentIdEquals(a.id, std::wstring_view{ selectedId }))
            {
                selectedIndex = idx;
            }
            idx++;
        }

        if (items.Size() > 0)
        {
            AgentComboBox().SelectedIndex(selectedIndex);
        }
        else
        {
            AgentComboBox().SelectedIndex(-1);
        }
        _UpdateAutomaticApprovalState();
        _UpdateAgentProbeWarning();
    }

    winrt::hstring FreOverlay::_SelectedAgentId()
    {
        if (const auto selected = AgentComboBox().SelectedItem())
        {
            if (const auto entry = selected.try_as<winrt::TerminalApp::FreAgentEntry>())
            {
                return entry.Id();
            }
        }
        return {};
    }

    void FreOverlay::_UpdateAutomaticApprovalState()
    {
        if (!_settings)
        {
            return;
        }

        const auto canEnable = _settings.GlobalSettings().CanEnableAgentPaneYoloModeForAgent(
            _SelectedAgentId());
        const auto toggle = AutomaticApprovalToggle();
        if (!canEnable)
        {
            toggle.IsOn(false);
        }
        toggle.IsEnabled(canEnable);
        AutomaticApprovalSetting().Visibility(
            canEnable ? Visibility::Visible : Visibility::Collapsed);
    }

    void FreOverlay::_OnAgentSelectionChanged(
        const IInspectable& /*sender*/,
        const SelectionChangedEventArgs& /*args*/)
    {
        if (!_updatingAgentComboBox)
        {
            _agentSelectionExplicitlyChanged = true;
            _UpdateAutomaticApprovalState();
        }

        _UpdateAgentProbeWarning();
    }

    void FreOverlay::_UpdateAgentProbeWarning()
    {
        const bool shouldOpen =
            SettingsPage().Visibility() == Visibility::Visible &&
            !_hostAgentSnapshot &&
            AgentComboBox().Items().Size() > 0;
        AgentProbeWarning().IsOpen(shouldOpen);
    }

    // ── Initialize ──────────────────────────────────────────────────────

    void FreOverlay::UpdateSettings(const winrt::Microsoft::Terminal::Settings::Model::CascadiaSettings& settings)
    {
        _settings = settings;
        _UpdateAutomaticApprovalState();
    }

    void FreOverlay::Initialize(const winrt::Microsoft::Terminal::Settings::Model::CascadiaSettings& settings)
    {
        _autoInstallCopilotAfterCompletion = false;
        _welcomeCardCornerRadius.reset();
        _settings = settings;
        const auto& globals = _settings.GlobalSettings();
        _agentSelectionExplicitlyChanged = false;
        _hostAgentSnapshot = ::Microsoft::Terminal::AgentAvailability::ProbeHostAgentSnapshot();

        // Honor RTL languages on the FRE root grid. XAML cascades
        // FlowDirection down the tree and auto-mirrors HorizontalAlignment,
        // so this single line is enough to flip the entire two-page wizard
        // for any RTL language the OS knows about (and the qps-plocm
        // pseudo-locale used for validation). We honor the explicit
        // `Language` override from settings.json first (matches the way
        // AppLogic::_ApplyLanguageSettingChange resolves it), then fall
        // back to the OS preferred UI language.
        {
            winrt::hstring language = globals.Language();
            if (language.empty())
            {
                try
                {
                    const auto langs = winrt::Windows::Globalization::ApplicationLanguages::Languages();
                    if (langs && langs.Size() > 0)
                    {
                        language = langs.GetAt(0);
                    }
                }
                CATCH_LOG();
            }
            // Explicit on both branches so that re-initializing the
            // same overlay element for a different language correctly
            // resets the cascade — Initialize is called every time the
            // FRE is shown, and the underlying XAML element is reused.
            using winrt::Windows::UI::Xaml::FlowDirection;
            RootGrid().FlowDirection(::Microsoft::Terminal::RtlHelper::IsRtlLocale(language)
                                         ? FlowDirection::RightToLeft
                                         : FlowDirection::LeftToRight);
        }

        // Set subtitle Run texts (can't use x:Uid for <Run> inside <Hyperlink>)
        WelcomeSubtitlePrefix().Text(RS_(L"FreOverlay_WelcomeSubtitlePrefix"));
        WelcomeSubtitleLink().Text(RS_(L"FreOverlay_WelcomeSubtitleLink"));
        SettingsSubtitlePrefix().Text(RS_(L"FreOverlay_SettingsSubtitlePrefix"));
        SettingsSubtitleLink().Text(RS_(L"FreOverlay_SettingsSubtitleLink"));
        {
            const ScopedResourceLoader settingsResources{
                L"Microsoft.Terminal.Settings.Editor/Resources"
            };
            AutomaticApprovalTitle().Text(
                settingsResources.GetLocalizedString(L"AIAgents_YoloMode/Header"));
            AutomaticApprovalDescription().Text(
                settingsResources.GetLocalizedString(L"AIAgents_YoloMode/HelpText"));
        }
        // Split the description on "ACP" (locked token) so it can be rendered as an inline Hyperlink.
        {
            const auto descStr = RS_(L"FreOverlay_AgentDescription/Text");
            const std::wstring_view desc{ descStr };
            constexpr std::wstring_view token{ L"ACP" };
            const auto pos = desc.find(token);
            if (pos != std::wstring_view::npos)
            {
                AgentDescriptionBefore().Text(winrt::hstring{ desc.substr(0, pos) });
                AgentDescriptionAcpToken().Text(winrt::hstring{ token });
                AgentDescriptionAfter().Text(winrt::hstring{ desc.substr(pos + token.size()) });
            }
            else
            {
                // Fallback (shouldn't happen — ACP is locked): degrade to plain text.
                AgentDescriptionBefore().Text(winrt::hstring{ desc });
            }
        }

        AutomaticApprovalToggle().IsOn(globals.EffectiveAgentPaneYoloMode());

        // Populate the agent ComboBox from the policy-filtered availability
        // snapshot. Native Claude/Codex installations remain visible when only
        // their shared npx prerequisite is missing.
        AgentProbeWarning().Message(RS_(L"FreOverlay_AgentProbeUnavailable"));
        Automation::AutomationProperties::SetName(
            AgentProbeWarning(), RS_(L"FreOverlay_AgentProbeUnavailable"));
        _PopulateAgentComboBox(false);

        // Agent dropdown — show policy notice if AllowedAgents GPO is active
        if (globals.IsAgentPolicyLocked())
        {
            const auto policyText = RS_(L"FreOverlay_PolicyLocked");
            AgentPolicyNotice().Text(policyText);
            AgentPolicyNotice().Visibility(Visibility::Visible);
            Automation::AutomationProperties::SetHelpText(AgentComboBox(), policyText);
        }

        // Populate pane position ComboBox
        auto posItems = PanePositionComboBox().Items();
        posItems.Clear();
        posItems.Append(winrt::box_value(RS_(L"FreOverlay_PanePositionBottom")));
        posItems.Append(winrt::box_value(RS_(L"FreOverlay_PanePositionRight")));
        posItems.Append(winrt::box_value(RS_(L"FreOverlay_PanePositionLeft")));
        posItems.Append(winrt::box_value(RS_(L"FreOverlay_PanePositionTop")));

        const auto currentPos = globals.AgentPanePosition();
        if (currentPos == L"right") PanePositionComboBox().SelectedIndex(1);
        else if (currentPos == L"left") PanePositionComboBox().SelectedIndex(2);
        else if (currentPos == L"top") PanePositionComboBox().SelectedIndex(3);
        else PanePositionComboBox().SelectedIndex(0); // default: bottom

        // Only FRE offers a new default. Do not change the model default or
        // replace a startup preference the user has already saved.
        {
            const ScopedResourceLoader settingsResources{
                L"Microsoft.Terminal.Settings.Editor/Resources"
            };
            const auto items = StartupComboBox().Items();
            items.Clear();
            items.Append(winrt::box_value(settingsResources.GetLocalizedString(L"Globals_FirstWindowPreferenceDefaultProfile/Content")));
            items.Append(winrt::box_value(settingsResources.GetLocalizedString(L"Globals_FirstWindowPreferencePersistedLayout/Content")));
            items.Append(winrt::box_value(settingsResources.GetLocalizedString(L"Globals_FirstWindowPreferencePersistedLayoutAndContent/Content")));
            const auto preference = globals.HasFirstWindowPreference() ?
                globals.FirstWindowPreference() : FirstWindowPreference::PersistedLayoutAndContent;
            StartupComboBox().SelectedIndex(static_cast<int32_t>(preference));
        }

        // Map the two persisted settings to the single error-detection choice.
        // EffectiveAutoFixEnabled already accounts for both the auto-fix policy
        // and detection being disabled.
        const auto detectionMode = !globals.EffectiveAutoErrorDetectionEnabled()
            ? ErrorDetectionMode::Off
            : globals.EffectiveAutoFixEnabled()
            ? ErrorDetectionMode::DetectAndFix
            : ErrorDetectionMode::Detect;
        _SetErrorDetectionMode(detectionMode);
        SessionManagementToggle().IsOn(globals.EffectiveAgentSessionManagementEnabled());

        const bool autoFixLocked = globals.IsAutoFixPolicyLocked();
        ErrorDetectionAutoFixOption().IsEnabled(!autoFixLocked);
        ErrorDetectionPolicyNotice().Visibility(autoFixLocked ? Visibility::Visible : Visibility::Collapsed);
        // Accessibility: explain why this dropdown option is disabled.
        Automation::AutomationProperties::SetHelpText(
            ErrorDetectionAutoFixOption(),
            autoFixLocked ? RS_(L"FreOverlay_ErrorDetectionAutoFixPolicyLocked") : winrt::hstring{});
        if (autoFixLocked)
        {
            const auto policyText = RS_(L"FreOverlay_ErrorDetectionAutoFixPolicyLocked");
            ErrorDetectionPolicyNotice().Text(policyText);
        }

        // Session management toggle — honour AllowAgentSessionHooks GPO
        if (globals.IsAgentSessionHooksPolicyLocked())
        {
            SessionManagementToggle().IsOn(false);
            SessionManagementToggle().IsEnabled(false);
            const auto policyText = RS_(L"FreOverlay_PolicyLocked");
            SessionHooksPolicyNotice().Text(policyText);
            SessionHooksPolicyNotice().Visibility(Visibility::Visible);
            // Accessibility: explain why the toggle is disabled
            Automation::AutomationProperties::SetHelpText(SessionManagementToggle(), policyText);
        }

        // ── Accessibility: set AutomationProperties.Name so screen readers
        //    announce controls and pages correctly. Re-uses existing x:Uid
        //    .Text values from Resources.resw — no extra keys needed.
        Automation::AutomationProperties::SetName(
            WelcomePage(), RS_(L"FreOverlay_WelcomeTitle/Text"));
        Automation::AutomationProperties::SetName(
            SettingsPage(), RS_(L"FreOverlay_SettingsTitle/Text"));
        Automation::AutomationProperties::SetName(
            ErrorDetectionComboBox(), RS_(L"FreOverlay_ErrorDetectionLabel/Text"));
        Automation::AutomationProperties::SetName(
            AutomaticApprovalToggle(), AutomaticApprovalTitle().Text());
        Automation::AutomationProperties::SetName(
            SessionManagementToggle(), RS_(L"FreOverlay_SessionLabel/Text"));
        Automation::AutomationProperties::SetName(
            AgentComboBox(), RS_(L"FreOverlay_AgentLabel/Text"));
        Automation::AutomationProperties::SetName(
            PanePositionComboBox(), RS_(L"FreOverlay_PanePositionLabel/Text"));
        Automation::AutomationProperties::SetName(
            StartupComboBox(), RS_(L"FreOverlay_StartupLabel/Text"));
        Automation::AutomationProperties::SetHelpText(
            StartupComboBox(), RS_(L"FreOverlay_StartupDescription/Text"));

        // Seed the SavingProgressRing's accessible name. The progress
        // helpers update it to the current step before moving the ring.
        Automation::AutomationProperties::SetName(
            SavingProgressRing(), RS_(L"FreOverlay_SettingUp"));

    }

    // ── Error detection mode ────────────────────────────────────────────

    FreOverlay::ErrorDetectionMode FreOverlay::_CurrentErrorDetectionMode()
    {
        const auto comboBox = ErrorDetectionComboBox();
        if (!comboBox)
        {
            return ErrorDetectionMode::Off;
        }

        switch (comboBox.SelectedIndex())
        {
        case static_cast<int32_t>(ErrorDetectionMode::Detect):
            return ErrorDetectionMode::Detect;
        case static_cast<int32_t>(ErrorDetectionMode::DetectAndFix):
            return ErrorDetectionMode::DetectAndFix;
        default:
            return ErrorDetectionMode::Off;
        }
    }

    void FreOverlay::_SetErrorDetectionMode(ErrorDetectionMode mode)
    {
        if (mode == ErrorDetectionMode::DetectAndFix &&
            _settings &&
            _settings.GlobalSettings().IsAutoFixPolicyLocked())
        {
            mode = ErrorDetectionMode::Detect;
        }

        if (const auto comboBox = ErrorDetectionComboBox())
        {
            comboBox.SelectedIndex(static_cast<int32_t>(mode));
        }
    }

    void FreOverlay::_OnSettingsFormScrollerSizeChanged(
        const IInspectable& /*sender*/,
        const SizeChangedEventArgs& /*args*/)
    {
        _UpdateSettingsFormWidth();
    }

    void FreOverlay::_UpdateSettingsFormWidth()
    {
        const auto scroller = SettingsFormScroller();
        const auto stack = SettingsFormStack();
        const auto errorDetectionComboBox = ErrorDetectionComboBox();
        if (!scroller || !stack || !errorDetectionComboBox)
        {
            return;
        }

        const Size unconstrained{
            std::numeric_limits<float>::max(),
            std::numeric_limits<float>::max(),
        };

        double longestDescriptionWidth = 0;
        const auto measureDescription = [&](const TextBlock& description) {
            description.Measure(unconstrained);
            longestDescriptionWidth = std::max(
                longestDescriptionWidth,
                static_cast<double>(description.DesiredSize().Width));
        };
        measureDescription(AgentDescriptionText());
        measureDescription(PanePositionDescriptionText());
        measureDescription(ErrorDetectionDescriptionText());
        measureDescription(SessionDescriptionText());
        double longestControlWidth = AgentComboBox().MinWidth();
        longestControlWidth = std::max(longestControlWidth, PanePositionComboBox().MinWidth());
        longestControlWidth = std::max(longestControlWidth, errorDetectionComboBox.Width());

        constexpr double cardHorizontalPadding = 32;
        constexpr double columnSpacing = 24;
        constexpr double maximumFormWidth = 1000;
        const double desiredWidth =
            longestDescriptionWidth +
            columnSpacing +
            longestControlWidth +
            cardHorizontalPadding;

        const double viewportWidth = scroller.ViewportWidth() > 0
            ? scroller.ViewportWidth()
            : scroller.ActualWidth();
        if (viewportWidth > 0)
        {
            stack.Width(std::min({ desiredWidth, viewportWidth, maximumFormWidth }));
        }
    }

    // ── Page navigation ─────────────────────────────────────────────────

    void FreOverlay::_OnNextButtonClick(const IInspectable& /*sender*/,
                                        const RoutedEventArgs& /*args*/)
    {
        WelcomePage().Visibility(Visibility::Collapsed);
        SettingsPage().Visibility(Visibility::Visible);
        if (_firstRun)
        {
            _firstRun->phase = FirstRun::Phase::Settings;
        }

        // Focus the Save button so Enter triggers it on the Settings page.
        Dispatcher().RunAsync(winrt::Windows::UI::Core::CoreDispatcherPriority::Low,
            [weak = get_weak()]() {
                if (auto self = weak.get())
                {
                    self->_UpdateSettingsFormWidth();
                    self->_UpdateAgentProbeWarning();
                    self->SaveButton().Focus(FocusState::Programmatic);
                }
            });
    }

    // ── WinGet install helper ───────────────────────────────────────────
    //
    // Installs a package via the WinGet COM/WinRT API
    // (`Microsoft.Management.Deployment.PackageManager`) instead of
    // shelling out to `winget.exe`.
    //
    // Why this matters:
    //
    // The CLI path doesn't work for us. winget.exe, when launched from
    // a packaged GUI parent (which IT is), runs through an App Execution
    // Alias activation that breaks stdio inheritance — child writes
    // nothing to whatever pipe/file we redirect to. We verified across
    // 6 spawn variants (NUL stdin, pipe stdin, GetStdHandle stdin,
    // combined vs split pipes, plus `cmd.exe /c "winget … > tempfile 2>&1"`)
    // that the captured output is consistently 0 bytes for real failures.
    // This is a Microsoft design limitation, not a winget bug:
    // packaged-from-packaged stdio inheritance is documented as unsupported
    // (see https://github.com/microsoft/winget-cli/issues/504).
    //
    // The COM API bypasses the alias activation entirely — it calls
    // AppInstaller's out-of-proc COM server directly via CoCreateInstance
    // (CLSCTX_LOCAL_SERVER, no child process spawn). We get back a
    // structured InstallResult with InstallResultStatus, ExtendedErrorCode
    // (the same HRESULT that the CLI would have printed), and
    // InstallerErrorCode — far better diagnostics than the CLI ever gave
    // us, and reliably available from packaged context.

    namespace
    {
        using namespace winrt::Microsoft::Management::Deployment;

        // Enum-to-string helpers — log values are human-readable instead
        // of bare ints, so anyone reading the log can grep the winmd /
        // PackageManager.idl directly without an enum reference table.

        constexpr const char* ConnectStatusName(ConnectResultStatus s) noexcept
        {
            switch (s)
            {
            case ConnectResultStatus::Ok: return "Ok";
            case ConnectResultStatus::CatalogError: return "CatalogError";
            case ConnectResultStatus::SourceAgreementsNotAccepted: return "SourceAgreementsNotAccepted";
            default: return "Unknown";
            }
        }

        constexpr const char* FindStatusName(FindPackagesResultStatus s) noexcept
        {
            switch (s)
            {
            case FindPackagesResultStatus::Ok: return "Ok";
            case FindPackagesResultStatus::BlockedByPolicy: return "BlockedByPolicy";
            case FindPackagesResultStatus::CatalogError: return "CatalogError";
            case FindPackagesResultStatus::InvalidOptions: return "InvalidOptions";
            case FindPackagesResultStatus::InternalError: return "InternalError";
            default: return "Unknown";
            }
        }

        constexpr const char* InstallStatusName(InstallResultStatus s) noexcept
        {
            switch (s)
            {
            case InstallResultStatus::Ok: return "Ok";
            case InstallResultStatus::BlockedByPolicy: return "BlockedByPolicy";
            case InstallResultStatus::CatalogError: return "CatalogError";
            case InstallResultStatus::InternalError: return "InternalError";
            case InstallResultStatus::InvalidOptions: return "InvalidOptions";
            case InstallResultStatus::DownloadError: return "DownloadError";
            case InstallResultStatus::InstallError: return "InstallError";
            case InstallResultStatus::ManifestError: return "ManifestError";
            case InstallResultStatus::NoApplicableInstallers: return "NoApplicableInstallers";
            case InstallResultStatus::NoApplicableUpgrade: return "NoApplicableUpgrade";
            case InstallResultStatus::PackageAgreementsNotAccepted: return "PackageAgreementsNotAccepted";
            default: return "Unknown";
            }
        }

        // Copy winget's own diagnostic logs from AppInstaller's DiagOutputDir
        // into our per-version `winget\` subfolder, so the bug-report zip
        // picks them up alongside `terminal-agent-pane.log`.
        //
        // Why this matters: our [FRE] log only records the final
        // InstallResultStatus + HRESULT + InstallerErrorCode. The winget
        // COM API internally writes a much more detailed trace (HTTP
        // request URLs, retry attempts, hash/signature verification,
        // installer-exec arguments, MSI verbose output) to its own log
        // files. When `winget install GitHub.Copilot` fails on a user's
        // box, that detailed trace is what tells us *why* — without it,
        // bug reports come down to "install failed, here's a generic
        // HRESULT". Colocating the logs gives us triage-grade diagnostics.
        //
        // Filtering: anything `.log` modified at or after `since` in the
        // DiagOutputDir is copied. We avoid filename-prefix assumptions
        // (winget has historically used `WinGet-*.log`, but a future
        // release could add `WinGetCOM-*.log` or similar and we'd
        // silently miss it).
        //
        // Defensive size caps: skip any single file larger than
        // kPerFileCapBytes and abort the loop once kTotalCapBytes have
        // been copied. Without these, a stale clock, an aggressive
        // verbose-MSI run, or unrelated concurrent winget activity could
        // dump tens of MB into our log folder.
        //
        // DiagOutputDir path is `Microsoft.DesktopAppInstaller_8wekyb3d8bbwe\`
        // hardcoded. This package family name has been stable for 5+
        // years; if it ever moves, the helper logs "DiagOutputDir not
        // found" and returns — no exception bubbles to the install
        // coroutine.
        //
        // Timeout caveat: when the install path hits our 20-min hard
        // cap, winget's underlying installer may still be running when
        // we copy its log. The captured file may therefore be
        // truncated (missing the very last entries). We do not delay
        // copy on timeout because winget can keep writing for an
        // arbitrary additional time — a bounded sleep would not
        // reliably get the "final" log, just the "slightly less
        // truncated" one. Engineers needing the absolutely final
        // contents can grab the source files from DiagOutputDir
        // directly post-mortem.
        //
        // noexcept-from-caller: every failure mode (env var missing,
        // ACL deny, disk full, file lock race) is swallowed with a log
        // line. The install flow never sees an exception from here.
        static void _CopyWingetLogsSince(std::filesystem::file_time_type since) noexcept
        {
            try
            {
                // Defensive caps. Per-file cap protects against a single
                // verbose-MSI log eating our disk; total cap is the
                // ceiling across all files in this capture.
                constexpr std::uintmax_t kPerFileCapBytes = 25ULL * 1024ULL * 1024ULL;  // 25 MB
                constexpr std::uintmax_t kTotalCapBytes = 50ULL * 1024ULL * 1024ULL;    // 50 MB

                wchar_t localAppData[MAX_PATH]{};
                const DWORD lenWritten =
                    GetEnvironmentVariableW(L"LOCALAPPDATA", localAppData, MAX_PATH);
                // Treat both "missing" (0) and "would have truncated"
                // (>= MAX_PATH) as "give up" — a multi-thousand-char
                // %LOCALAPPDATA% is unusual enough that capturing logs
                // for that user isn't worth the extra alloc dance.
                if (lenWritten == 0 || lenWritten >= MAX_PATH)
                {
                    return;
                }
                const std::filesystem::path diagDir =
                    std::filesystem::path{ localAppData } /
                    L"Packages" /
                    L"Microsoft.DesktopAppInstaller_8wekyb3d8bbwe" /
                    L"LocalState" /
                    L"DiagOutputDir";

                std::error_code ec;
                if (!std::filesystem::exists(diagDir, ec) || ec)
                {
                    _agentPaneLog("[FRE] winget DiagOutputDir not present, skipping log capture");
                    return;
                }

                const auto destDir = ::IntelligentTerminal::LogDirVersioned() / L"winget";
                std::filesystem::create_directories(destDir, ec);
                if (ec)
                {
                    return;
                }

                int copied = 0;
                int skipped = 0;
                std::uintmax_t totalBytes = 0;

                // Iterate explicitly with `increment(ec)` instead of
                // range-for: the latter's `operator++` can throw on
                // filesystem races (file deleted mid-scan, antivirus
                // contention), which would unwind out of our noexcept
                // contract via the outer catch. Explicit increment lets
                // us treat every iteration step as a soft failure that
                // skips the entry and continues.
                std::filesystem::directory_iterator it{ diagDir, ec };
                const std::filesystem::directory_iterator end{};
                if (ec)
                {
                    _agentPaneLog(fmt::format(
                        "[FRE] winget log capture: failed to open DiagOutputDir ({})",
                        ec.message()));
                    return;
                }
                while (it != end)
                {
                    const auto entryPath = it->path();
                    bool entryHandled = false;

                    if (it->is_regular_file(ec) && !ec &&
                        entryPath.extension() == L".log")
                    {
                        const auto mtime = std::filesystem::last_write_time(entryPath, ec);
                        const auto fileSize = !ec ? std::filesystem::file_size(entryPath, ec) : 0;
                        if (!ec && mtime >= since)
                        {
                            if (fileSize > kPerFileCapBytes)
                            {
                                _agentPaneLog(fmt::format(
                                    "[FRE] winget log capture: skipping {} (size {} > per-file cap {})",
                                    winrt::to_string(entryPath.filename().wstring()),
                                    fileSize,
                                    kPerFileCapBytes));
                                ++skipped;
                                entryHandled = true;
                            }
                            else if (totalBytes + fileSize > kTotalCapBytes)
                            {
                                _agentPaneLog(fmt::format(
                                    "[FRE] winget log capture: total cap {} reached after {} files; stopping",
                                    kTotalCapBytes,
                                    copied));
                                break;
                            }
                            else
                            {
                                std::filesystem::copy_file(
                                    entryPath,
                                    destDir / entryPath.filename(),
                                    std::filesystem::copy_options::overwrite_existing,
                                    ec);
                                if (ec)
                                {
                                    ++skipped;
                                }
                                else
                                {
                                    ++copied;
                                    totalBytes += fileSize;
                                }
                                entryHandled = true;
                            }
                        }
                    }
                    (void)entryHandled;
                    ec.clear();

                    it.increment(ec);
                    if (ec)
                    {
                        // Soft-stop on iterator failure — better to
                        // report partial capture than to throw.
                        _agentPaneLog(fmt::format(
                            "[FRE] winget log capture: iterator error ({}); stopping early",
                            ec.message()));
                        break;
                    }
                }

                _agentPaneLog(fmt::format(
                    "[FRE] winget log capture: copied={} skipped={} bytes={} dest={}",
                    copied,
                    skipped,
                    totalBytes,
                    winrt::to_string(destDir.wstring())));
            }
            catch (...)
            {
                LOG_CAUGHT_EXCEPTION();
            }
        }
    }

    IAsyncOperation<int32_t> FreOverlay::_WingetInstallAsync(winrt::hstring packageId)
    {
        using namespace winrt::Microsoft::Management::Deployment;
        using Kind = FreWingetFailureKind;

        // Capture a weak reference so writes to _lastWinget* are safe even
        // if the overlay is destroyed mid-await (e.g. user dismissed the
        // window during a long install).
        auto weak = get_weak();

        // Snapshot the install start time before any winget work. Used as
        // the cutoff for the post-install DiagOutputDir log capture so we
        // pick up every log winget produced for this attempt — including
        // long-running install logs that started 10+ minutes ago — and not
        // logs from unrelated prior winget activity.
        const auto installStartTime = std::filesystem::file_time_type::clock::now();

        // Helper: persist diagnostic state to the instance (so the caller
        // can read it after our co_return), capture any fresh winget logs
        // from AppInstaller's DiagOutputDir on failure paths, and return
        // the encoded kind. Called from EVERY co_return — the
        // success/failure branch lives inside.
        //
        // Why only-on-failure for the log copy: the bug-report use case
        // for the colocated winget logs is "install failed, we need
        // triage details". Successful installs don't need the extra
        // logs, and copying them anyway would (a) waste a few MB of
        // disk per FRE run for no benefit, and (b) silently include any
        // unrelated concurrent winget activity captured by the mtime
        // window into the bug-report zip (e.g. URLs to private package
        // sources the user happened to be browsing in another shell).
        auto finish = [&weak, installStartTime](Kind k, int32_t hr, uint32_t installerErr) {
            if (auto self = weak.get())
            {
                self->_lastWingetHr = hr;
                self->_lastWingetInstallerErrorCode = installerErr;
            }
            if (k != Kind::Success)
            {
                _CopyWingetLogsSince(installStartTime);
            }
            return static_cast<int32_t>(k);
        };

        // Copy packageId before switching threads (coroutine parameter safety)
        auto id = winrt::hstring{ packageId };

        // Local diagnostic state. Written to the instance fields only via
        // `finish(...)` immediately before each co_return, so the caller
        // always sees consistent (kind, hr, installerErr) tuples and a
        // stale value never leaks across calls.
        int32_t hr = 0;
        uint32_t installerErr = 0;

        co_await winrt::resume_background();

        try
        {
            // ── 1. Activate the out-of-proc PackageManager COM server ──
            const PackageManager pm = WindowsPackageManagerFactory::CreatePackageManager();

            // ── 2. Connect to the winget catalog ──
            // Mirror the pattern used by `TerminalPage._FindPackageAsync`:
            // up to 3 attempts to absorb transient connection flakes.
            // Set AcceptSourceAgreements(true) — equivalent to the CLI's
            // --accept-source-agreements; without this, first-time winget
            // users (no prior agreement acceptance recorded) would hit
            // SourceAgreementsNotAccepted and be unable to install.
            auto catalogRef = pm.GetPredefinedPackageCatalog(PredefinedPackageCatalog::OpenWindowsCatalog);
            catalogRef.AcceptSourceAgreements(true);

            ConnectResult connectResult{ nullptr };
            for (int attempt = 0; attempt < 3; ++attempt)
            {
                connectResult = catalogRef.Connect();
                if (connectResult.Status() == ConnectResultStatus::Ok)
                {
                    break;
                }
            }
            if (connectResult.Status() != ConnectResultStatus::Ok)
            {
                _agentPaneLog(fmt::format(
                    "[FRE] winget catalog connect failed: {} (status={})",
                    ConnectStatusName(connectResult.Status()),
                    static_cast<int>(connectResult.Status())));
                // CatalogError during connect almost always means we
                // couldn't reach the catalog server (DNS / TLS / proxy /
                // firewall). The 1.8 contract doesn't expose
                // ConnectResult.ExtendedErrorCode so we can't whitelist
                // here — treat the catalog-error case as Network and
                // anything else (SourceAgreementsNotAccepted, future
                // statuses) as Generic.
                co_return finish(connectResult.Status() == ConnectResultStatus::CatalogError
                                     ? Kind::Network
                                     : Kind::Generic,
                                 hr, installerErr);
            }

            // ── 3. Find the package by exact ID ──
            auto filter = WindowsPackageManagerFactory::CreatePackageMatchFilter();
            filter.Field(PackageMatchField::Id);
            filter.Option(PackageFieldMatchOption::Equals);
            filter.Value(id);

            auto findOpts = WindowsPackageManagerFactory::CreateFindPackagesOptions();
            findOpts.Filters().Append(filter);
            findOpts.ResultLimit(1);

            const auto findResult = co_await connectResult.PackageCatalog().FindPackagesAsync(findOpts);

            if (findResult.Status() != FindPackagesResultStatus::Ok)
            {
                _agentPaneLog(fmt::format(
                    "[FRE] winget FindPackages failed: {} (status={})",
                    FindStatusName(findResult.Status()),
                    static_cast<int>(findResult.Status())));
                co_return finish(findResult.Status() == FindPackagesResultStatus::BlockedByPolicy
                                     ? Kind::BlockedByPolicy
                                     : Kind::Generic,
                                 hr, installerErr);
            }
            if (findResult.Matches().Size() == 0)
            {
                _agentPaneLog("[FRE] winget package not found: " + winrt::to_string(id));
                co_return finish(Kind::PackageNotFound, hr, installerErr);
            }

            const CatalogPackage package = findResult.Matches().GetAt(0).CatalogPackage();

            // ── 4. Configure install options and kick off install ──
            auto installOpts = WindowsPackageManagerFactory::CreateInstallOptions();
            installOpts.AcceptPackageAgreements(true);
            installOpts.PackageInstallMode(PackageInstallMode::Silent);
            installOpts.PackageInstallScope(PackageInstallScope::Any);

            const auto installOp = pm.InstallPackageAsync(package, installOpts);

            // ── 5. Bounded wait for install to complete ──
            // The COM API has no built-in timeout. Without one, a stuck
            // broker / unreachable installer would freeze the FRE Save
            // flow indefinitely. We allow up to 20 min (observed cold
            // installs are ~5-6 min, so 20 min covers the P99 with a
            // ~3x safety margin); at the 5 min mark we log a heads-up
            // so anyone tailing the log can tell "still running" apart
            // from "deadlocked".
            constexpr DWORD kInstallSoftWarnMs = 5 * 60 * 1000;  // 5 min
            constexpr DWORD kInstallHardCapMs = 20 * 60 * 1000;  // 20 min
            const auto startTick = GetTickCount64();
            bool warnedSoft = false;
            while (installOp.Status() == winrt::Windows::Foundation::AsyncStatus::Started)
            {
                const auto elapsed = GetTickCount64() - startTick;
                if (!warnedSoft && elapsed > kInstallSoftWarnMs)
                {
                    _agentPaneLog("[FRE] winget install: still running after 5 min, will hard-cancel at 20 min");
                    warnedSoft = true;
                }
                if (elapsed > kInstallHardCapMs)
                {
                    // Cancel is best-effort — if the installer's already
                    // running, it may keep going in the background. We
                    // surface that nuance in the user-facing Timeout
                    // message (see FreOverlay_InstallError_Timeout).
                    _agentPaneLog("[FRE] winget install: hard timeout after 20 min, cancelling");
                    installOp.Cancel();
                    co_return finish(Kind::Timeout, hr, installerErr);
                }
                co_await winrt::resume_after(std::chrono::milliseconds(500));
            }
            const auto installResult = installOp.GetResults();

            const auto status = installResult.Status();
            const auto exHr = installResult.ExtendedErrorCode();
            const auto rawInstallerErr = installResult.InstallerErrorCode();
            hr = static_cast<int32_t>(exHr);
            installerErr = rawInstallerErr;

            if (status != InstallResultStatus::Ok)
            {
                _agentPaneLog(fmt::format(
                    "[FRE] winget install failed: {} (status={}) hr=0x{:08X} installerErr={}",
                    InstallStatusName(status),
                    static_cast<int>(status),
                    static_cast<uint32_t>(exHr),
                    rawInstallerErr));

                Kind kind = Kind::Generic;
                switch (status)
                {
                case InstallResultStatus::BlockedByPolicy:
                    kind = Kind::BlockedByPolicy;
                    break;
                case InstallResultStatus::NoApplicableInstallers:
                    kind = Kind::NoCompatibleInstaller;
                    break;
                case InstallResultStatus::DownloadError:
                    // Network whitelist gates the user-facing "check your
                    // VPN" message — anything else (hash/cert/disk/AV)
                    // falls back to Generic so we don't send the user
                    // chasing the wrong problem.
                    kind = _IsNetworkLikeHResult(hr)
                               ? Kind::Network
                               : Kind::Generic;
                    break;
                case InstallResultStatus::InstallError:
                    kind = Kind::InstallerFailed;
                    break;
                // CatalogError / InternalError / ManifestError /
                // InvalidOptions / NoApplicableUpgrade /
                // PackageAgreementsNotAccepted / unknown future values
                // → Generic. CatalogError is a special case: it often
                // has a winget-specific or network HRESULT attached
                // (e.g. APPINSTALLER_CLI_ERROR_BLOCKED_BY_POLICY if the
                // catalog is GP-blocked, or a WinINet DNS code if the
                // source server is unreachable), so route through the
                // full classifier instead of just the network check.
                case InstallResultStatus::CatalogError:
                    kind = _ClassifyWingetHResult(hr);
                    break;
                default:
                    kind = Kind::Generic;
                    break;
                }
                co_return finish(kind, hr, installerErr);
            }

            // Surface RebootRequired so the caller / log readers can see
            // it. GitHub.Copilot never sets this; some MSI-style packages
            // (e.g. Node.js LTS) theoretically might. We still return
            // Success because the install itself succeeded — the caller's
            // post-install steps (PATH refresh, hook install) may or may
            // not work fully until reboot, but that's the caller's call
            // and we shouldn't fail an otherwise-successful install.
            if (installResult.RebootRequired())
            {
                _agentPaneLog("[FRE] winget install: ok (reboot required)");
            }

            co_return finish(Kind::Success, 0, 0);
        }
        catch (const winrt::hresult_error& e)
        {
            hr = static_cast<int32_t>(e.code().value);
            _agentPaneLog(fmt::format(
                "[FRE] winget exception: hr=0x{:08X} msg={}",
                static_cast<uint32_t>(hr),
                winrt::to_string(e.message())));
            // _ClassifyWingetHResult recognizes APPINSTALLER_CLI_ERROR_*
            // codes (e.g. 0x8A15003A == BLOCKED_BY_POLICY), so a GP
            // block surfaces as Kind::BlockedByPolicy with the
            // actionable "contact IT admin" message instead of the
            // generic "(error code 0x8A15003A)" fallback.
            co_return finish(_ClassifyWingetHResult(hr), hr, installerErr);
        }
        catch (...)
        {
            LOG_CAUGHT_EXCEPTION();
            co_return finish(Kind::Generic, hr, installerErr);
        }
    }

    // Conservative network-class HRESULT whitelist. We list the specific
    // WinINet / WinHTTP / Winsock codes that genuinely indicate a network
    // problem (DNS failure, connection refused/timed out, TLS handshake
    // failure, etc.). We deliberately do NOT include:
    //  * HTTP-status HRESULTs (0x80190xxx) — HTTP 404 / 403 / 5xx aren't
    //    "check your VPN" situations, they mean the request reached the
    //    server.
    //  * RPC_E_* — those are COM/service activation failures, not network.
    //  * Whole facility ranges — too easy to misclassify edge cases.
    //
    // Names in trailing comments are the macros from winhttp.h / wininet.h
    // / winsock2.h, kept here so we don't need to pull those headers in.
    bool FreOverlay::_IsNetworkLikeHResult(int32_t hr) noexcept
    {
        switch (static_cast<uint32_t>(hr))
        {
        // FACILITY_INTERNET (12xxx range) — WinINet & WinHTTP share these
        case 0x80072EE2: // ERROR_INTERNET_TIMEOUT / ERROR_WINHTTP_TIMEOUT       (12002)
        case 0x80072EE7: // ERROR_INTERNET_NAME_NOT_RESOLVED                    (12007)
        case 0x80072EFD: // ERROR_INTERNET_CANNOT_CONNECT                       (12029)
        case 0x80072EFE: // ERROR_INTERNET_CONNECTION_ABORTED                   (12030)
        case 0x80072EFF: // ERROR_INTERNET_CONNECTION_RESET                     (12031)
        case 0x80072F8F: // ERROR_INTERNET_SECURITY_CHANNEL_ERROR (TLS)         (12175)
        // FACILITY_WIN32 (Winsock 100xx, mapped via HRESULT_FROM_WIN32)
        case 0x80072742: // WSAENETDOWN          (10050)
        case 0x80072743: // WSAENETUNREACH       (10051)
        case 0x80072744: // WSAENETRESET         (10052)
        case 0x80072745: // WSAECONNABORTED      (10053)
        case 0x80072746: // WSAECONNRESET        (10054)
        case 0x8007274C: // WSAETIMEDOUT         (10060)
        case 0x8007274D: // WSAECONNREFUSED      (10061)
        case 0x80072751: // WSAEHOSTUNREACH      (10065)
        case 0x80072AF9: // WSAHOST_NOT_FOUND    (11001)
        case 0x80072AFC: // WSANO_DATA           (11004)
            return true;
        default:
            return false;
        }
    }

    // Map a raw HRESULT to the most-specific FreWingetFailureKind we can
    // infer. Used in two places:
    //  * the catch block of _WingetInstallAsync, where winget COM throws
    //    APPINSTALLER_CLI_ERROR_* codes directly (this is how policy
    //    blocks surface — winget throws 0x8A15003A *before* it ever
    //    returns an InstallResult);
    //  * the CatalogError install-status branch, where the structured
    //    Status is generic but the ExtendedErrorCode tells us why.
    //
    // The match order matters. APPINSTALLER_CLI_ERROR_* codes are
    // checked first because their meaning is unambiguous; the network
    // whitelist comes last as a transport-level fallback.
    //
    // Code names come from
    // https://github.com/microsoft/winget-cli/blob/master/src/AppInstallerSharedLib/Public/AppInstallerErrors.h
    // and are kept here as comments so we don't need to take a header
    // dependency on the winget-cli repo.
    FreOverlay::FreWingetFailureKind FreOverlay::_ClassifyWingetHResult(int32_t hr) noexcept
    {
        using Kind = FreWingetFailureKind;
        switch (static_cast<uint32_t>(hr))
        {
        // BlockedByPolicy family — group policy disabled winget or a
        // specific source/feature. Triggered by setting
        // HKLM\SOFTWARE\Policies\Microsoft\Windows\AppInstaller\EnableAppInstaller
        // (and friends) to 0.
        case 0x8A15003A: // APPINSTALLER_CLI_ERROR_BLOCKED_BY_POLICY
        case 0x8A15001B: // APPINSTALLER_CLI_ERROR_MSSTORE_BLOCKED_BY_POLICY
        case 0x8A15001C: // APPINSTALLER_CLI_ERROR_MSSTORE_APP_BLOCKED_BY_POLICY
        case 0x8A15001D: // APPINSTALLER_CLI_ERROR_EXPERIMENTAL_FEATURE_DISABLED
        case 0x8A15010F: // APPINSTALLER_CLI_ERROR_INSTALL_BLOCKED_BY_POLICY (install-phase variant of 0x8A15003A)
            return Kind::BlockedByPolicy;

        // Network / download failure codes that winget itself attaches
        // (separate from the generic WinINet/Winsock whitelist below).
        // INSTALL_NO_NETWORK is winget self-diagnosing "no network";
        // DOWNLOAD_FAILED is the install-phase wrapper around any
        // transport error during package download.
        case 0x8A150008: // APPINSTALLER_CLI_ERROR_DOWNLOAD_FAILED
        case 0x8A150107: // APPINSTALLER_CLI_ERROR_INSTALL_NO_NETWORK
            return Kind::Network;

        // Manifest was found but no installer entry matches this
        // machine's OS / architecture / scope. Usually surfaces as
        // InstallResultStatus::NoApplicableInstallers, but cover the
        // exception form for older winget versions / unusual flows.
        case 0x8A150010: // APPINSTALLER_CLI_ERROR_NO_APPLICABLE_INSTALLER
            return Kind::NoCompatibleInstaller;

        // No manifest with the requested package ID exists in any
        // configured source. Usually surfaces as
        // findResult.Matches().Size() == 0, but defensive coverage for
        // the exception form.
        case 0x8A150014: // APPINSTALLER_CLI_ERROR_NO_APPLICATIONS_FOUND
            return Kind::PackageNotFound;
        }

        // No winget-specific match — fall back to the transport-level
        // network whitelist (DNS / connect / TLS), then Generic.
        if (_IsNetworkLikeHResult(hr))
        {
            return Kind::Network;
        }
        return Kind::Generic;
    }

    // ── Hooks install helper ────────────────────────────────────────────

    IAsyncOperation<bool> FreOverlay::_InstallHooksAsync(winrt::hstring agentId)
    {
        auto id = std::wstring{ agentId };

        co_await winrt::resume_background();

        // Deterministic packaged-E2E fault injection. Package identity gates
        // this to Dev-branded MSIX builds in both Debug and Release; Store,
        // Preview, Canary, and unpackaged builds never inspect the marker.
        UINT32 familyLength = 0;
        if (GetCurrentPackageFamilyName(&familyLength, nullptr) == ERROR_INSUFFICIENT_BUFFER && familyLength != 0)
        {
            std::wstring familyName(familyLength, L'\0');
            if (GetCurrentPackageFamilyName(&familyLength, familyName.data()) == ERROR_SUCCESS)
            {
                familyName.resize(::wcslen(familyName.c_str()));
                if (familyName.starts_with(L"IntelligentTerminal_"))
                {
                    const auto failureMarker =
                        std::filesystem::path{ winrt::Windows::Storage::ApplicationData::Current().LocalFolder().Path().c_str() } /
                        L"fre-e2e-hooks-failure";
                    std::error_code ec;
                    if (std::filesystem::exists(failureMarker, ec) && !ec)
                    {
                        _agentPaneLog("[FRE] E2E: forcing hooks install failure");
                        co_return false;
                    }
                }
            }
        }

        namespace Wta = ::Microsoft::Terminal::WtaProcess;

        const auto wtaPath = Wta::ResolveWtaExePath();
        // Extend PATH so CLIs installed after Terminal started are
        // discoverable by the hooks installer.
        auto envBlock = Wta::BuildExtendedPathEnvBlock();
        auto args = L"hooks install --cli " + id;
        co_return Wta::RunWtaAndWait(wtaPath, args, 60'000, envBlock.empty() ? nullptr : envBlock.data());
    }

    // ── Save + install flow ─────────────────────────────────────────────

    // Surface a single blocking problem in the bottom-left error area. Only
    // one problem is shown at a time so the layout stays compact; each problem
    // links to step-by-step manual-setup docs.
    void FreOverlay::_ShowProblem(FreProblemKind kind)
    {
        if (_firstRun)
        {
            switch (kind)
            {
            case FreProblemKind::WingetMissing: _firstRun->Blocked(FirstRun::Problem::Prerequisite); break;
            case FreProblemKind::ShellIntegrationExecutionPolicy: _firstRun->Blocked(FirstRun::Problem::Policy); break;
            case FreProblemKind::ShellIntegration: _firstRun->Blocked(FirstRun::Problem::ShellIntegration); break;
            case FreProblemKind::Hooks: _firstRun->Blocked(FirstRun::Problem::Hooks); break;
            }
        }
        // Base doc; prerequisites and shell integration deep-link to a section.
        static constexpr std::wstring_view baseUrl{ L"https://aka.ms/intelligent-terminal-dependency" };

        std::wstring url{ baseUrl };

        // RS_ requires string literals (the resource keys are extracted at
        // build time), so set the message per-branch rather than via a
        // variable key.
        switch (kind)
        {
        case FreProblemKind::WingetMissing:
            ErrorText().Text(RS_(L"FreOverlay_InstallErrorWingetMissing"));
            url += L"#1-winget-windows-package-manager";
            break;
        case FreProblemKind::ShellIntegrationExecutionPolicy:
            ErrorText().Text(RS_(L"FreOverlay_InstallErrorShellIntegrationExecutionPolicy"));
            url += L"#41-powershell";
            // The automatic CurrentUser remediation did not unblock shell
            // integration. Turn off error detection so the user can continue;
            // they can re-enable it after fixing an overriding policy.
            _SetErrorDetectionMode(ErrorDetectionMode::Off);
            if (_settings)
            {
                _settings.GlobalSettings().AutoErrorDetectionEnabled(false);
                _settings.GlobalSettings().AutoFixEnabled(false);
            }
            break;
        case FreProblemKind::ShellIntegration:
            ErrorText().Text(RS_(L"FreOverlay_InstallErrorShellIntegration"));
            url += L"#4-shell-integration";
            // Remediation: turn off error detection so the user can save and
            // continue without it.
            _SetErrorDetectionMode(ErrorDetectionMode::Off);
            if (_settings)
            {
                _settings.GlobalSettings().AutoErrorDetectionEnabled(false);
                _settings.GlobalSettings().AutoFixEnabled(false);
            }
            break;
        case FreProblemKind::Hooks:
            ErrorText().Text(RS_(L"FreOverlay_InstallErrorHooks"));
            url += L"#36-agent-hooks-for-session-management";
            // Remediation: turn off session management so the user can save and
            // continue without it.
            SessionManagementToggle().IsOn(false);
            break;
        }

        _FinalizeProblemDisplay(url);
    }

    // Render a winget install failure with package + failure-kind specific
    // text. The mapping from FreWingetFailureKind → resource template is the
    // user-facing half of the COM API rewrite: structured InstallResultStatus
    // values become actionable, distinct messages instead of the previous
    // one-size-fits-all "check your network and try again". The help-link
    // URL is keyed on the package so it still deep-links to the right
    // manual-setup section.
    void FreOverlay::_ShowWingetProblem(FreWingetPackage package,
                                        FreWingetFailureKind kind,
                                        int32_t hr,
                                        uint32_t installerErrorCode)
    {
        static constexpr std::wstring_view baseUrl{ L"https://aka.ms/intelligent-terminal-dependency" };
        std::wstring url{ baseUrl };

        // Per-package: URL anchor + display name. The display name is a
        // localized resource (Copilot's name doesn't translate, but
        // "Node.js (LTS)" might be punctuated differently in some
        // locales — keep it loc-controlled either way).
        winrt::hstring packageName;
        switch (package)
        {
        case FreWingetPackage::Copilot:
            url += L"#31-github-copilot-cli";
            packageName = RS_(L"FreOverlay_PackageDisplayName_Copilot");
            break;
        case FreWingetPackage::Node:
            url += L"#2-nodejs-lts--shared-prerequisite";
            packageName = RS_(L"FreOverlay_PackageDisplayName_Node");
            break;
        }

        // Pre-format the numeric codes in C++ instead of relying on
        // resource-side format specs (`{1:08X}` is not portable across
        // every resource consumer, and pre-formatting also guarantees
        // ASCII hex digits regardless of the user's locale digit shape).
        const winrt::hstring hrStr{ fmt::format(L"0x{:08X}", static_cast<uint32_t>(hr)) };
        const winrt::hstring installerStr{ std::to_wstring(installerErrorCode) };

        // RS_fmt requires literal keys (extracted at build time), so the
        // template selection is a switch rather than a key-lookup.
        std::wstring text;
        switch (kind)
        {
        case FreWingetFailureKind::Network:
            text = RS_fmt(L"FreOverlay_InstallError_Network", packageName);
            break;
        case FreWingetFailureKind::BlockedByPolicy:
            text = RS_fmt(L"FreOverlay_InstallError_BlockedByPolicy", packageName);
            break;
        case FreWingetFailureKind::PackageNotFound:
            text = RS_fmt(L"FreOverlay_InstallError_PackageNotFound", packageName);
            break;
        case FreWingetFailureKind::NoCompatibleInstaller:
            text = RS_fmt(L"FreOverlay_InstallError_NoCompatibleInstaller", packageName);
            break;
        case FreWingetFailureKind::InstallerFailed:
            // If the installer reported a specific exit code, surface it.
            // Otherwise (winget said InstallError but InstallerErrorCode
            // is 0 — installer crashed without an exit code, winget
            // didn't capture one, etc.), claiming "reported error
            // (code 0)" would mislead the user. Fall back to the
            // Generic template with the HRESULT, or GenericNoCode if
            // we also lack an HRESULT.
            if (installerErrorCode != 0)
            {
                text = RS_fmt(L"FreOverlay_InstallError_InstallerFailed", packageName, installerStr);
            }
            else if (hr != 0)
            {
                text = RS_fmt(L"FreOverlay_InstallError_Generic", packageName, hrStr);
            }
            else
            {
                text = RS_fmt(L"FreOverlay_InstallError_GenericNoCode", packageName);
            }
            break;
        case FreWingetFailureKind::Timeout:
            text = RS_fmt(L"FreOverlay_InstallError_Timeout", packageName);
            break;
        case FreWingetFailureKind::Success:
            // Caller shouldn't invoke us on Success — fall through to
            // the no-code Generic template so a bug here surfaces a
            // readable message instead of "error code 0x00000000".
        case FreWingetFailureKind::Generic:
        default:
            // When hr == 0 we have no actionable error code to show
            // (e.g. catalog connect / package search failed before any
            // installer ran). Use the no-code template so users don't
            // see the misleading "(error code 0x00000000)".
            if (hr == 0)
            {
                text = RS_fmt(L"FreOverlay_InstallError_GenericNoCode", packageName);
            }
            else
            {
                text = RS_fmt(L"FreOverlay_InstallError_Generic", packageName, hrStr);
            }
            break;
        }
        ErrorText().Text(winrt::hstring{ text });

        _FinalizeProblemDisplay(url);
    }

    void FreOverlay::_FinalizeProblemDisplay(const std::wstring& url)
    {
        ErrorHelpRun().Text(RS_(L"FreOverlay_ErrorHelpLink"));
        ErrorHelpLink().NavigateUri(Uri{ winrt::hstring{ url } });
        ErrorPanel().Visibility(Visibility::Visible);

        // Rebuild from cached availability so prerequisite changes already
        // recorded by this FRE instance are reflected without another probe.
        _PopulateAgentComboBox(true);

        // Narrator: order matters. Fire the error notification FIRST,
        // BEFORE any focus transitions, so the assertive announcement
        // is queued before the Save-button focus event that
        // _SetSavingState(false) emits below. Without this ordering,
        // some Narrator versions announce "Save button" first and the
        // actual error message sounds like an afterthought.
        //
        // The ErrorText carries LiveSetting="Assertive" in XAML, but
        // live regions don't fire reliably for Text changes that
        // happen while the hosting element is still Collapsed (we set
        // the text above before flipping Visibility). Uses SaveButton
        // as the peer source (matches the FRE welcome pattern in
        // TerminalPage::_ShowFreOverlay) because UserControl peers
        // don't propagate notifications to Narrator reliably.
        if (auto peer = Automation::Peers::FrameworkElementAutomationPeer::FromElement(SaveButton()))
        {
            peer.RaiseNotificationEvent(
                Automation::Peers::AutomationNotificationKind::Other,
                Automation::Peers::AutomationNotificationProcessing::ImportantMostRecent,
                ErrorText().Text(),
                L"FreInstallErrorAnnouncement");
        }

        // Re-enable editing so the user can adjust selections and retry.
        // _SetSavingState(false) parks focus on SaveButton as its safe
        // default — fine for the success path (where the overlay
        // immediately collapses) but suboptimal here: a Narrator user
        // would be told the error and then find their focus on the
        // generic Save button, with no clear cue that they're "on the
        // error" or what they can do about it. Override the focus to
        // the help-link inside the ErrorPanel — it's the only
        // actionable element in the error area, and pressing Enter
        // there opens the manual-fix docs (the natural next action
        // after hearing the error). The user can Shift+Tab back to
        // SaveButton if they want to retry instead.
        _SetSavingState(false);
        ErrorHelpLink().Focus(FocusState::Programmatic);
    }

    IAsyncAction FreOverlay::_SaveAndInstallAsync()
    {
        auto weak = get_weak();
        _autoInstallCopilotAfterCompletion = false;
        // Capture the dispatcher while we're definitely on the UI thread.
        // After any subsequent `co_await` that resumes on a background
        // thread (e.g. _WingetInstallAsync, _InstallHooksAsync), calling
        // `Dispatcher()` directly would implicitly dereference `this` —
        // which is UB if the FRE overlay was destroyed mid-await (user
        // closed the tab / window / quit the app during a long winget
        // install). The captured value is a ref-counted CoreDispatcher,
        // independent of `this`'s lifetime.
        const auto dispatcher = Dispatcher();

        // 1. Read selections on the UI thread
        winrt::hstring displayedAgentId;
        if (const auto selected = AgentComboBox().SelectedItem())
        {
            if (const auto entry = selected.try_as<winrt::TerminalApp::FreAgentEntry>())
            {
                displayedAgentId = entry.Id();
            }
        }
        namespace Reg = ::Microsoft::Terminal::Settings::Model::AgentRegistry;
        const auto allowedAgents = Reg::FilteredAcpAgents();
        const auto agentDecision = ::Microsoft::Terminal::AgentAvailability::DecideFreAgentSelection(
            allowedAgents,
            std::wstring_view{ displayedAgentId },
            std::wstring_view{ _settings.GlobalSettings().EffectiveAcpAgent() },
            _agentSelectionExplicitlyChanged);

        const auto errorDetectionMode = _CurrentErrorDetectionMode();
        const bool errorDetectionEnabled = errorDetectionMode != ErrorDetectionMode::Off;
        const bool autoFixEnabled = errorDetectionMode == ErrorDetectionMode::DetectAndFix;

        if (_settings)
        {
            const auto& globals = _settings.GlobalSettings();
            if (agentDecision.persistSelection)
            {
                globals.AcpAgent(displayedAgentId);
                namespace Reg = ::Microsoft::Terminal::Settings::Model::AgentRegistry;
                if (Reg::SupportsDelegate(displayedAgentId) &&
                    (Reg::AgentIdEquals(Reg::CliExecutable(displayedAgentId), displayedAgentId) ||
                     ::Microsoft::Terminal::AgentAvailability::IsAgentCliInstalled(displayedAgentId)))
                {
                    globals.DelegateAgent(displayedAgentId);
                }
            }
            globals.AgentPaneYoloMode(AutomaticApprovalToggle().IsOn());
            globals.ClearAgentPaneYoloModeIfUnavailableDefault();
            globals.ClearAgentPaneYoloModeIfPolicyBlocked();
            globals.AutoErrorDetectionEnabled(errorDetectionEnabled);
            globals.AutoFixEnabled(autoFixEnabled);
            const auto startupIndex = StartupComboBox().SelectedIndex();
            if (startupIndex >= static_cast<int32_t>(FirstWindowPreference::DefaultProfile) &&
                startupIndex <= static_cast<int32_t>(FirstWindowPreference::PersistedLayoutAndContent))
            {
                globals.FirstWindowPreference(static_cast<FirstWindowPreference>(startupIndex));
            }
            if (!globals.IsAgentSessionHooksPolicyLocked())
            {
                globals.AgentSessionManagementEnabled(SessionManagementToggle().IsOn());
            }

            const auto posIdx = PanePositionComboBox().SelectedIndex();
            switch (posIdx)
            {
            case 1: globals.AgentPanePosition(L"right"); break;
            case 2: globals.AgentPanePosition(L"left"); break;
            case 3: globals.AgentPanePosition(L"top"); break;
            default: globals.AgentPanePosition(L"bottom"); break;
            }
        }

        // An automatically displayed fallback is not an implicit user choice.
        // Use it for setup work only when it represents the effective built-in
        // setting, or when the user explicitly selected it.
        const winrt::hstring agentId{ agentDecision.setupAgentId };

        // 2. Enter the "saving" state: disable the form, raise the
        // SavingOverlay, disable the Save button, and start the progressive
        // checklist. Hide any previous error.
        _BeginProgressAttempt(agentId);
        _BeginProgressStep(ProgressStep::Setup);
        _SetSavingState(true);
        ErrorPanel().Visibility(Visibility::Collapsed);
        _FinishProgressStep(ProgressStep::Setup, ProgressResult::Completed);
        _BeginProgressStep(ProgressStep::Agent);

        // 3. Install launch prerequisites that must exist before the first
        // terminal is created. Copilot installation is intentionally deferred
        // to WTA Setup so a missing agent cannot keep the user in FRE.
        const bool needsNode = ::Microsoft::Terminal::AgentAvailability::NeedsFreNodeBootstrap(
            _hostAgentSnapshot,
            std::wstring_view{ agentId });

        _agentPaneLog("[FRE] Save: agent=" + winrt::to_string(agentId)
            + " needsNode=" + (needsNode ? "y" : "n")
            + " detect=" + (errorDetectionEnabled ? "on" : "off")
            + " autoFix=" + (autoFixEnabled ? "on" : "off")
            + " automaticApproval=" + (AutomaticApprovalToggle().IsOn() ? "on" : "off")
            + " hooks=" + (SessionManagementToggle().IsOn() ? "on" : "off"));

        // If any bootstrap step needs winget, make sure winget itself is
        // available before kicking off the install — otherwise the user
        // gets a generic "install failed" error that wrongly points at
        // the package's docs instead of the winget setup docs.
        //
        // Note: `_IsWingetInstalled()` checks for `winget.exe` on PATH,
        // which is the CLI's App Execution Alias. `_WingetInstallAsync`
        // itself now uses the WinGet COM API and does not strictly
        // require the alias to be on PATH (only AppInstaller / the COM
        // server). In practice the alias and the COM server are
        // installed/uninstalled together with AppInstaller, so this
        // check still correctly distinguishes "winget environment
        // present" from "winget environment absent" in 99%+ of cases.
        // The edge case (alias disabled while AppInstaller present) is
        // rare enough that incorrectly showing WingetMissing is
        // acceptable; the user docs still apply.
        if (needsNode)
        {
            if (!_IsWingetInstalled())
            {
                _agentPaneLog("[FRE] winget not found on PATH");
                _FinishProgressStep(ProgressStep::Agent, ProgressResult::Failed);
                _ShowProblem(FreProblemKind::WingetMissing);
                co_return;
            }

        }
        if (needsNode)
        {
            _agentPaneLog("[FRE] Installing Node.js via winget");
            const auto kindInt = co_await _WingetInstallAsync(L"OpenJS.NodeJS.LTS");
            // The helper resumes on a background thread, so return to the UI
            // thread before touching XAML state.
            co_await winrt::resume_foreground(dispatcher);
            auto self = weak.get();
            if (!self) co_return;
            const auto kind = static_cast<FreWingetFailureKind>(kindInt);
            _agentPaneLog("[FRE] Node.js install: " +
                          std::string(kind == FreWingetFailureKind::Success ? "ok" : "FAILED"));
            if (kind != FreWingetFailureKind::Success)
            {
                _FinishProgressStep(ProgressStep::Agent, ProgressResult::Failed);
                if (_firstRun)
                {
                    _firstRun->Blocked(FirstRun::Problem::Prerequisite);
                }
                _ShowWingetProblem(FreWingetPackage::Node,
                                   kind,
                                   _lastWingetHr,
                                   _lastWingetInstallerErrorCode);
                co_return;
            }

            // The successful Node bootstrap is authoritative for this FRE
            // instance. Update the cached snapshot so a later retry after an
            // unrelated hooks/shell error does not reinstall Node.
            if (_hostAgentSnapshot)
            {
                _hostAgentSnapshot->npxFound = true;
                for (auto& [_, status] : _hostAgentSnapshot->availability)
                {
                    if (status.nativeCliFound && status.requiresNpx)
                    {
                        status.launchReady = true;
                    }
                }
            }
        }

        // After installing prerequisites, refresh the current process's PATH
        // from the Windows registry so generic executable checks and child
        // processes can find freshly-installed CLIs without restarting.
        if (needsNode)
        {
            _agentPaneLog("[FRE] Refreshing process PATH from registry");
            try
            {
                ::Microsoft::Terminal::WtaProcess::RefreshProcessPath();

                // Verify WinGet\Links is now on PATH
                wchar_t localAppData[MAX_PATH]{};
                GetEnvironmentVariableW(L"LOCALAPPDATA", localAppData, MAX_PATH);
                if (localAppData[0])
                {
                    auto wingetLinks = std::wstring(localAppData) + L"\\Microsoft\\WinGet\\Links";
                    wchar_t pathBuf[32767]{};
                    GetEnvironmentVariableW(L"PATH", pathBuf, 32767);
                    std::wstring path{ pathBuf };
                    bool hasLinks = (path.find(wingetLinks) != std::wstring::npos);
                    _agentPaneLog("[FRE] PATH after refresh: WinGet\\Links " + std::string(hasLinks ? "present" : "MISSING"));
                }
            }
            catch (...)
            {
                _agentPaneLog("[FRE] RefreshProcessPath threw an exception");
                LOG_CAUGHT_EXCEPTION();
            }
        }

        _FinishProgressStep(ProgressStep::Agent, ProgressResult::Completed);

        // 4+5. Install shell integration and hooks. Run both, collect any
        // failures, then surface only the highest-priority one (see
        // _ShowProblem). Lower-priority failures are left enabled so the next
        // Save retries them.
        bool hooksFailed = false;
        bool shellIntegFailed = false;
        bool shellIntegEpBlocked = false;

        // 4. Shell integration — only when error detection is enabled.
        if (errorDetectionEnabled)
        {
            auto self = weak.get();
            if (!self)
                co_return;

            _BeginProgressStep(ProgressStep::ErrorDetection);
            _agentPaneLog("[FRE] Installing shell integration");

            const auto installShellIntegration = ShellIntegrationSweep::PrepareInstall(
                _settings,
                ShellIntegrationSweep::InstallTargets::All);

            co_await winrt::resume_background();
            namespace PowerShell = ::Microsoft::Terminal::ShellIntegration::Powershell;

            const auto remediation = PowerShell::RemediateExecutionPoliciesForCurrentUser();
            const auto logPolicyProbe = [](const char* phase,
                                           const char* host,
                                           const PowerShell::ExecutionPolicyProbeResult& probe) {
                _agentPaneLog(std::string{ "[FRE] EP remediation " } + phase + " " + host +
                              " status=" + std::to_string(static_cast<int>(probe.status)) +
                              " policy='" + winrt::to_string(winrt::hstring{ probe.policy }) + "'" +
                              " timeout=" + (probe.process.timedOut ? "1" : "0") +
                              " error=" + std::to_string(probe.process.error) +
                              " exit=" + std::to_string(probe.process.exitCode));
            };
            logPolicyProbe("pre", "pwsh", remediation.pwshBefore);
            logPolicyProbe("pre", "winPs", remediation.windowsPowerShellBefore);

            if (remediation.attempted)
            {
                const auto logSetter = [](const char* host, const PowerShell::PowerShellProcessResult& setter) {
                    _agentPaneLog(std::string{ "[FRE] EP remediation set " } + host +
                                  " launched=" + (setter.launched ? "1" : "0") +
                                  " timeout=" + (setter.timedOut ? "1" : "0") +
                                  " error=" + std::to_string(setter.error) +
                                  " exit=" + std::to_string(setter.exitCode));
                };
                if (remediation.pwshBefore.status == PowerShell::ExecutionPolicyStatus::Blocked)
                {
                    logSetter("pwsh", remediation.pwshSetter);
                }
                if (remediation.windowsPowerShellBefore.status == PowerShell::ExecutionPolicyStatus::Blocked)
                {
                    logSetter("winPs", remediation.windowsPowerShellSetter);
                }
                if (remediation.verificationAttempted)
                {
                    logPolicyProbe("post", "pwsh", remediation.pwshAfter);
                    logPolicyProbe("post", "winPs", remediation.windowsPowerShellAfter);
                }
            }

            auto remediationSucceeded = remediation.succeeded;
#ifdef _DEBUG
            const auto remediationFailureMarker =
                std::filesystem::path{ winrt::Windows::Storage::ApplicationData::Current().LocalFolder().Path().c_str() } /
                L"fre-e2e-policy-remediation-failure";
            std::error_code remediationFailureMarkerError;
            if (std::filesystem::exists(remediationFailureMarker, remediationFailureMarkerError) &&
                !remediationFailureMarkerError)
            {
                _agentPaneLog("[FRE] E2E: forcing execution-policy remediation failure");
                remediationSucceeded = false;
            }
#endif

            ShellIntegrationSweep::InstallSweepResults results{};
            if (!remediationSucceeded)
            {
                _agentPaneLog("[FRE] EP remediation FAILED; skipping shell integration");
                shellIntegFailed = true;
                shellIntegEpBlocked = true;
            }
            else
            {
                _agentPaneLog(remediation.attempted ?
                                  "[FRE] EP remediation succeeded" :
                                  "[FRE] EP remediation not needed");
                // Profile-gated install: a user keeping only "Developer
                // PowerShell for VS" (Windows PowerShell) and no pwsh
                // profile must not get a pwsh integration block written.
                // RunInstall reports a skipped shell as
                // success-already-installed so the FRE failure verdict
                // (below) doesn't flag a missing shell as a failure.
                const auto policyCheck = PowerShell::ExecutionPoliciesVerifiedForInstall(remediation) ?
                                             ShellIntegrationSweep::PowerShellPolicyCheck::AlreadyVerified :
                                             ShellIntegrationSweep::PowerShellPolicyCheck::Probe;
                results = installShellIntegration(policyCheck);
            }
            const auto& pwsh7Result = results.pwsh;
            const auto& windowsPsResult = results.windowsPowerShell;
            const auto& bashResult = results.bash;
            const auto& wslResults = results.wsl;

            if (remediationSucceeded)
            {
                std::string detail = "[FRE] Shell integration: pwsh7=";
                detail += pwsh7Result.success ? "ok" : "FAILED";
                if (!pwsh7Result.success && !pwsh7Result.errorMessage.empty())
                    detail += " (" + winrt::to_string(winrt::hstring{ pwsh7Result.errorMessage }) + ")";
                detail += " winPs=";
                detail += windowsPsResult.success ? "ok" : "FAILED";
                if (!windowsPsResult.success && !windowsPsResult.errorMessage.empty())
                    detail += " (" + winrt::to_string(winrt::hstring{ windowsPsResult.errorMessage }) + ")";
                detail += " bash=";
                detail += bashResult.success ? "ok" : "FAILED";
                if (!bashResult.success && !bashResult.errorMessage.empty())
                    detail += " (" + winrt::to_string(winrt::hstring{ bashResult.errorMessage }) + ")";
                for (const auto& [distName, r] : wslResults)
                {
                    detail += " wsl(" + winrt::to_string(winrt::hstring{ distName }) + ")=";
                    detail += r.success ? "ok" : "FAILED";
                    if (!r.success && !r.errorMessage.empty())
                        detail += " (" + winrt::to_string(winrt::hstring{ r.errorMessage }) + ")";
                }
                _agentPaneLog(detail);
            }

            // Shell integration is treated as failed when EITHER
            // PowerShell host's install fails. Both hosts are part of
            // the user's primary shell family and the install is
            // best-effort idempotent — if pwsh7 isn't installed,
            // InstallForTarget returns success-with-empty-error
            // because the file write succeeds harmlessly; only a real
            // write failure or an execution-policy block reaches here.
            // Bash and WSL failures are NOT counted here: users
            // without Git Bash or without (running) WSL would
            // otherwise see false-alarm errors on every FRE / Save.
            if (!remediationSucceeded || !pwsh7Result.success || !windowsPsResult.success)
            {
                shellIntegFailed = true;
                // If either host's failure was specifically the execution
                // policy, surface the policy-specific message instead of the
                // generic write-failed one. The user needs different
                // remediation (Set-ExecutionPolicy / GPO) vs. a transient
                // file write failure.
                if (pwsh7Result.executionPolicyBlocked || windowsPsResult.executionPolicyBlocked)
                {
                    shellIntegEpBlocked = true;
                }
            }

            bool shellIntegWarning = !bashResult.success;
            for (const auto& [_, result] : wslResults)
            {
                if (!result.success)
                {
                    shellIntegWarning = true;
                    break;
                }
            }

            co_await winrt::resume_foreground(dispatcher);
            self = weak.get();
            if (!self)
                co_return;

            if (_firstRun)
            {
                _firstRun->lastPolicy = !remediationSucceeded ? FirstRun::Policy::Failed :
                                        remediation.attempted ? FirstRun::Policy::Remediated :
                                                                FirstRun::Policy::NotNeeded;
            }
            _FinishProgressStep(
                ProgressStep::ErrorDetection,
                shellIntegFailed  ? ProgressResult::Failed :
                shellIntegWarning ? ProgressResult::Warning :
                                    ProgressResult::Completed);
        }

        // 5. Hooks — skip if GPO blocks it or settings unavailable.
        if (SessionManagementToggle().IsOn() &&
            _settings &&
            !_settings.GlobalSettings().IsAgentSessionHooksPolicyLocked() &&
            ::Microsoft::Terminal::Settings::Model::AgentRegistry::SupportsSessionHooks(agentId))
        {
            auto self = weak.get();
            if (!self)
                co_return;

            _BeginProgressStep(ProgressStep::Sessions);
            _agentPaneLog("[FRE] Installing hooks for " + winrt::to_string(agentId));
            bool hooksOk = co_await _InstallHooksAsync(agentId);
            // Helper internally does co_await winrt::resume_background(),
            // so the continuation may resume on a thread-pool thread.
            // Hop back to the UI thread before the subsequent
            // XAML access and any later _ShowProblem call. Without this,
            // XAML access from the thread pool throws RPC_E_WRONG_THREAD,
            // which IAsyncAction swallows — the SavingOverlay would then be
            // stuck with no error surfaced.
            co_await winrt::resume_foreground(dispatcher);
            self = weak.get();
            if (!self)
                co_return;

            _agentPaneLog("[FRE] Hooks install: " + std::string(hooksOk ? "ok" : "FAILED"));
            hooksFailed = !hooksOk;
            _FinishProgressStep(
                ProgressStep::Sessions,
                hooksOk ? ProgressResult::Completed : ProgressResult::Failed);
        }

        // Surface only the highest-priority failure. Shell integration outranks
        // hooks; the unshown failure stays enabled and is retried on next Save.
        if (hooksFailed || shellIntegFailed)
        {
            const auto problemKind = shellIntegEpBlocked ? FreProblemKind::ShellIntegrationExecutionPolicy
                                                        : shellIntegFailed ? FreProblemKind::ShellIntegration
                                                                           : FreProblemKind::Hooks;
            _agentPaneLog("[FRE] Showing problem: "
                + std::string(problemKind == FreProblemKind::ShellIntegrationExecutionPolicy ? "ShellIntegrationExecutionPolicy" :
                              problemKind == FreProblemKind::ShellIntegration ? "ShellIntegration" :
                                                                               "Hooks"));
            co_await winrt::resume_foreground(dispatcher);
            auto self = weak.get();
            if (!self) co_return;

            _ShowProblem(problemKind);
            co_return;
        }

        // 6. Resume UI thread before touching controls / raising events
        co_await winrt::resume_foreground(dispatcher);
        {
            auto self = weak.get();
            if (!self) co_return;

            _agentPaneLog("[FRE] Completed — raising Completed event");
            _autoInstallCopilotAfterCompletion = agentId == L"copilot";
            if (_firstRun)
            {
                _firstRun->phase = FirstRun::Phase::Saved;
            }
            // Restore the editable state before raising Completed so that
            // if anything keeps the overlay alive a moment longer, it
            // doesn't appear stuck in the "saving" visual.
            _SetSavingState(false);
            Completed.raise(*this, nullptr);
        }
    }

    // ── Button handlers ─────────────────────────────────────────────────

    void FreOverlay::_OnSaveButtonClick(const IInspectable& /*sender*/,
                                        const RoutedEventArgs& /*args*/)
    {
        _SaveAndInstallAsync();
    }

    void FreOverlay::_OnCloseButtonClick(const IInspectable& /*sender*/,
                                         const RoutedEventArgs& /*args*/)
    {
        _autoInstallCopilotAfterCompletion = false;
        if (_firstRun)
        {
            _firstRun->phase = FirstRun::Phase::Dismissed;
        }
        Completed.raise(*this, nullptr);
    }

    // ── No-op: kept for IDL compatibility ───────────────────────────────

    void FreOverlay::ResetDragOffset()
    {
    }

    // ── Saving state ────────────────────────────────────────────────────

    // Toggle the overlay between "saving / installing" and "idle / editable".
    //
    // - The settings ScrollViewer is disabled as a group while saving.
    //   IsEnabled on an ancestor propagates an "effectively disabled"
    //   state to descendants (it ANDs with each child's own IsEnabled)
    //   without clobbering the per-control IsEnabled values, so
    //   policy-driven disables (locked toggles, etc.) survive when we
    //   restore. Crucially, IsEnabled blocks keyboard input too —
    //   unlike IsHitTestVisible, which is pointer-only and would leave
    //   Tab / Space / arrows working on the form mid-install.
    // - The SavingOverlay (a semi-opaque Border sitting in the same
    //   Grid cell as the form, z-stacked on top) shows the progressive
    //   setup checklist. Its Background also catches any stray pointer
    //   input the disabled form might still surface.
    // - The Save button is gated separately so an Enter keypress can't
    //   re-fire the click while we're already saving.
    void FreOverlay::_SetSavingState(bool saving)
    {
        _agentPaneLog(std::string("[FRE] saving state: ") + (saving ? "ON" : "OFF"));

        // Guard against being called before InitializeComponent has populated
        // the named XAML elements — matches the pattern used elsewhere in
        // this file (see _SetErrorDetectionMode).
        auto scroller = SettingsFormScroller();
        auto overlay = SavingOverlay();
        auto ring = SavingProgressRing();
        auto save = SaveButton();
        if (!scroller || !overlay || !ring || !save)
        {
            return;
        }

        // Saving-state transition note. Order intentionally accepts
        // two focus changes in close succession on entry:
        //   (1) save.IsEnabled(false) below evicts focus from the
        //       SaveButton (the user just clicked Save, so focus was
        //       on it). XAML auto-moves focus to the next available
        //       tab stop; with the form also disabled, that's
        //       effectively "nowhere".
        //   (2) The deferred Dispatcher().RunAsync(Low) further down
        //       moves focus to the ProgressRing once layout settles
        //       (~one frame later — calling Focus() inline right
        //       after overlay.Visibility(Visible) silently fails
        //       because the ring isn't in the live visual tree yet).
        // The RaiseNotificationEvent ("Setting up...") fires
        // synchronously with ImportantMostRecent priority and
        // preempts the brief between-state focus eviction in
        // Narrator, so the user hears the operation name rather
        // than noise. We deliberately do NOT defer save.IsEnabled
        // alongside the focus call: that would create a window
        // where the user could re-click Save mid-install.
        //
        // On the way back (saving=false), we re-enable scroller and
        // save before calling save.Focus, so the focus target is
        // already enabled when XAML lands it.
        if (saving)
        {
            overlay.Visibility(Visibility::Visible);
            ring.IsActive(true);
            scroller.IsEnabled(false);
            save.IsEnabled(false);

            // Move focus to the ProgressRing AFTER the synchronous
            // layout work completes. Calling ring.Focus() right after
            // overlay.Visibility(Visible) silently fails — the ring
            // isn't in the live visual tree yet, Focus() returns false
            // (we don't see it because the return value is discarded),
            // and focus stays on the SaveButton the user just clicked.
            // Mirror the deferred-focus pattern used in
            // TerminalPage::_ShowFreOverlay (line ~955) for the FRE
            // NextButton: dispatch at Low priority so the focus call
            // runs after the visibility change has been laid out.
            //
            // Guard against the fast-success / fast-error race: on a
            // very quick install the synchronous flow can call
            // _SetSavingState(false) — collapsing the overlay — before
            // this deferred lambda fires. Re-check Visibility inside
            // the lambda so we don't pull focus back to a hidden ring.
            Dispatcher().RunAsync(
                winrt::Windows::UI::Core::CoreDispatcherPriority::Low,
                [weak = get_weak()]() {
                    auto self = weak.get();
                    if (!self) { return; }
                    auto o = self->SavingOverlay();
                    if (!o || o.Visibility() != Visibility::Visible) { return; }
                    if (auto r = self->SavingProgressRing())
                    {
                        r.Focus(FocusState::Programmatic);
                    }
                });

            // Narrator: the deferred focus above will eventually fire a
            // focus event with the ProgressRing's current step Name and
            // its "busy" state. RaiseNotificationEvent ensures the user
            // hears "Setting up..." immediately, before that deferred
            // focus lands. Uses SaveButton as the peer source (matches
            // the FRE welcome pattern in TerminalPage::_ShowFreOverlay)
            // because UserControl peers don't propagate notifications
            // to Narrator reliably; a concrete focusable Control does.
            if (auto peer = Automation::Peers::FrameworkElementAutomationPeer::FromElement(SaveButton()))
            {
                peer.RaiseNotificationEvent(
                    Automation::Peers::AutomationNotificationKind::Other,
                    Automation::Peers::AutomationNotificationProcessing::ImportantMostRecent,
                    RS_(L"FreOverlay_SettingUp"),
                    L"FreSavingAnnouncement");
            }
        }
        else
        {
            scroller.IsEnabled(true);
            save.IsEnabled(true);
            overlay.Visibility(Visibility::Collapsed);
            ring.IsActive(false);
            // Park focus on Save so a keyboard user (typically after an
            // error, where the form is re-enabled but ErrorPanel now
            // shows) can press Enter to retry without a mouse trip.
            save.Focus(FocusState::Programmatic);
        }
    }
}
