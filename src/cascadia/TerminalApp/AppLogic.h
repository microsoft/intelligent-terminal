// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#pragma once

#include "AppLogic.g.h"

#include "Jumplist.h"
#include "LanguageProfileNotifier.h"
#include "AppCommandlineArgs.h"
#include "TerminalWindow.h"
#include "ContentManager.h"
#include "AgentProviderTelemetry.h"
#include "../inc/AgentPolicy.h"

#include <inc/cppwinrt_utils.h>
#include <ThrottledFunc.h>
#include <string_view>

#ifdef UNIT_TESTING
// fwdecl unittest classes
namespace TerminalAppLocalTests
{
    class CommandlineTest;
};
#endif

namespace winrt::TerminalApp::implementation
{
    struct AppLogic : AppLogicT<AppLogic>
    {
    public:
        static AppLogic* Current() noexcept;
        static const Microsoft::Terminal::Settings::Model::CascadiaSettings CurrentAppSettings();

        AppLogic();

        void Create();
        bool IsRunningElevated() const noexcept;
        bool CanDragDrop() const noexcept;
        void ReloadSettings();
        void ReloadSettingsThrottled();
        void NotifyRootInitialized();
        void ShutdownBackgroundServices() noexcept;
        void DispatchHookLifecycle(bool startup) noexcept;
        void DispatchServicingHookCleanup() noexcept;
        bool DispatchSessionsEnabledHookLifecycle(std::wstring_view settingsPath) const noexcept;

        bool HasSettingsStartupActions() const noexcept;

        Microsoft::Terminal::Settings::Model::CascadiaSettings Settings() const noexcept;

        Windows::Foundation::Collections::IMapView<Microsoft::Terminal::Control::KeyChord, Microsoft::Terminal::Settings::Model::Command> GlobalHotkeys();

        TerminalApp::TerminalWindow CreateNewWindow();

        winrt::TerminalApp::ContentManager ContentManager();

        til::typed_event<winrt::Windows::Foundation::IInspectable, winrt::TerminalApp::SettingsLoadEventArgs> SettingsChanged;

    private:
        bool _isElevated{ false };
        bool _canDragDrop{ false };
        std::atomic<bool> _notifyRootInitializedCalled{ false };

        Microsoft::Terminal::Settings::Model::CascadiaSettings _settings{ nullptr };

        winrt::hstring _settingsLoadExceptionText;
        HRESULT _settingsLoadedResult = S_OK;
        bool _loadedInitialSettings = false;
        bool _usingDefaultSettings = false;
        ::TerminalApp::AgentProviderTelemetryBaseline _agentProviderTelemetryBaseline;

        bool _hasSettingsStartupActions{ false };
        ::TerminalApp::AppCommandlineArgs _settingsAppArgs;

        const Windows::System::DispatcherQueue _hostDispatcher{ Windows::System::DispatcherQueue::GetForCurrentThread() };
        std::shared_ptr<ThrottledFunc<>> _reloadSettings;

        std::vector<Microsoft::Terminal::Settings::Model::SettingsLoadWarnings> _warnings{};

        // These fields invoke _reloadSettings and must be destroyed before _reloadSettings.
        // (C++ destroys members in reverse-declaration-order.)
        winrt::com_ptr<LanguageProfileNotifier> _languageProfileNotifier;
        wil::unique_folder_change_reader_nothrow _reader;
        ::Microsoft::Terminal::Settings::Model::AgentPolicy::PolicyWatcher _machineAgentPolicyWatcher;
        ::Microsoft::Terminal::Settings::Model::AgentPolicy::PolicyWatcher _userAgentPolicyWatcher;

        TerminalApp::ContentManager _contentManager{ winrt::make<implementation::ContentManager>() };

        void _ApplyLanguageSettingChange() noexcept;
        void _LogAppCreatedTelemetry() const noexcept;

        [[nodiscard]] HRESULT _TryLoadSettings() noexcept;
        void _ProcessLazySettingsChanges();
        void _RegisterSettingsChange();
        void _RegisterAgentPolicyChange(HKEY root);
        bool _EnsureAgentPolicyWatchers(HKEY except = nullptr);
        void _OnAgentPolicyChange(HKEY root);
        void _DispatchHookLifecycle(bool startup, bool servicing) noexcept;
        void _UpdateWtaServicePolicy();

        void _setupFolderPathEnvVar();

#ifdef UNIT_TESTING
        friend class TerminalAppLocalTests::CommandlineTest;
#endif
    };
}

namespace winrt::TerminalApp::factory_implementation
{
    BASIC_FACTORY(AppLogic);
}
