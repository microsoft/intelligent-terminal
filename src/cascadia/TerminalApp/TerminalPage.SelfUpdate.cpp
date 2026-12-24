// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#include "pch.h"
#include "TerminalPage.h"
#include "TabStrip.h"
#include "SelfUpdateConfirmation.h"
#include "SelfUpdateNoticeState.h"
#include "SelfUpdateStartupChoice.h"
#include "../inc/TerminalUpdateClient.h"

#include <tuple>
#include <winrt/Windows.Storage.h>

using namespace winrt;
using namespace winrt::Windows::UI::Xaml;
using namespace winrt::Windows::UI::Xaml::Controls;

namespace
{
    using Notice = ::TerminalApp::SelfUpdateNoticeState;
    constexpr auto reminderKey = L"IntelligentTerminal.SelfUpdateReminder";

    std::optional<Notice::Reminder> LoadUpdateReminder() noexcept
    {
        try
        {
            const auto values = winrt::Windows::Storage::ApplicationData::Current().LocalSettings().Values();
            if (const auto record = values.TryLookup(reminderKey).try_as<winrt::Windows::Storage::ApplicationDataCompositeValue>())
            {
                const auto version = unbox_value_or<hstring>(record.TryLookup(L"Version"), hstring{});
                const auto expires = unbox_value_or<int64_t>(record.TryLookup(L"ExpiresUnixMilliseconds"), int64_t{ 0 });
                if (!version.empty() && expires > 0)
                {
                    return Notice::Reminder{ std::wstring{ version }, Notice::UtcTime{ std::chrono::milliseconds{ expires } } };
                }
            }
        }
        CATCH_LOG();
        return std::nullopt;
    }

    bool SaveUpdateReminder(const Notice::Reminder& reminder) noexcept
    {
        try
        {
            winrt::Windows::Storage::ApplicationDataCompositeValue record;
            record.Insert(L"Version", box_value(hstring{ reminder.version }));
            record.Insert(L"ExpiresUnixMilliseconds", box_value(reminder.expires.time_since_epoch().count()));
            // Write version and deadline together in package-private state, not settings.json.
            winrt::Windows::Storage::ApplicationData::Current().LocalSettings().Values().Insert(reminderKey, record);
            return true;
        }
        CATCH_LOG();
        return false;
    }

    // Shared across window UI threads.
    struct SelfUpdateUiSession
    {
        Notice notice;
        // Serialize reminder writes with version changes and actions from other windows.
        std::mutex mutex;
        std::shared_ptr<::TerminalApp::SelfUpdate::Client> client;
        std::wstring version;
        std::optional<Notice::Reminder> reminder;
        winrt::event<winrt::Windows::Foundation::EventHandler<winrt::Windows::Foundation::IInspectable>> changed;

        void Notify() noexcept
        {
            try
            {
                changed(nullptr, nullptr);
            }
            CATCH_LOG();
        }
    };

    SelfUpdateUiSession& UpdateUiSession()
    {
        static SelfUpdateUiSession session;
        return session;
    }
}

namespace winrt::TerminalApp::implementation
{
    void TerminalPage::_InitializeSelfUpdate()
    {
        if (_selfUpdateInitialized || !_tabStrip)
        {
            return;
        }
        _selfUpdateInitialized = true;
        auto& session = UpdateUiSession();
        const auto queue = Windows::System::DispatcherQueue::GetForCurrentThread();
        _selfUpdateNoticeChangedToken = session.changed.add([weak = get_weak(), queue](auto&&, auto&&) {
            try
            {
                queue.TryEnqueue([weak] {
                    if (const auto page = weak.get())
                    {
                        page->_RefreshSelfUpdateNotice();
                    }
                });
            }
            CATCH_LOG();
        });

        const auto strip = winrt::get_self<implementation::TabStrip>(_tabStrip);
        strip->SelfUpdateNotice().CloseButtonClick([weak = get_weak()](auto&&, auto&&) {
            auto& current = UpdateUiSession();
            {
                std::lock_guard lock{ current.mutex };
                current.notice.Dismiss();
            }
            current.Notify();
            if (const auto page = weak.get())
            {
                page->_FocusSidebarTerminalFallback();
            }
        });
        strip->SelfUpdateButton().Click([weak = get_weak()](auto&&, auto&&) {
            if (const auto page = weak.get())
            {
                page->_InstallSelfUpdate();
            }
        });
        strip->SelfUpdateRemindButton().Click([weak = get_weak()](auto&&, auto&&) {
            if (const auto page = weak.get())
            {
                page->_SnoozeSelfUpdate();
            }
        });
        _RefreshSelfUpdateNotice();
        if (session.notice.BeginCheck())
        {
            _CheckForSelfUpdate();
        }
    }

    void TerminalPage::_TearDownSelfUpdate() noexcept
    {
        if (_selfUpdateInitialized)
        {
            UpdateUiSession().changed.remove(_selfUpdateNoticeChangedToken);
        }
    }

    safe_void_coroutine TerminalPage::_CheckForSelfUpdate()
    {
        // No page access after suspension: closing the first window must not
        // cancel the process-wide check or require keeping its UI alive.
        co_await winrt::resume_background();
        auto& session = UpdateUiSession();
        bool available = false;
        try
        {
            auto client = std::make_shared<::TerminalApp::SelfUpdate::Client>();
            if (auto version = client->Check())
            {
                auto reminder = LoadUpdateReminder();
                std::lock_guard lock{ session.mutex };
                session.version = std::move(*version);
                session.client = std::move(client);
                session.reminder = std::move(reminder);
                available = true;
            }
        }
        catch (...)
        {
            // Automatic checking must not interrupt starting terminals/agents.
            LOG_CAUGHT_EXCEPTION();
        }
        session.notice.CompleteCheck(available);
        session.Notify();
    }

    void TerminalPage::_RefreshSelfUpdateNotice()
    {
        if (!_tabStrip || !_selfUpdateInitialized)
        {
            return;
        }
        auto& session = UpdateUiSession();
        const auto automatic = _settings.GlobalSettings().AutomaticallyInstallUpdates();
        const auto [state, snoozed, version] = [&] {
            std::lock_guard lock{ session.mutex };
            return std::tuple{ session.notice.Get(), session.notice.IsSnoozed(automatic, session.version, session.reminder), hstring{ session.version } };
        }();
        const auto available = state == Notice::State::Available && !snoozed;
        const auto preparing = state == Notice::State::Preparing;
        const auto strip = winrt::get_self<implementation::TabStrip>(_tabStrip);
        const auto notice = strip->SelfUpdateNotice();
        const auto installButton = strip->SelfUpdateButton();
        const auto remindButton = strip->SelfUpdateRemindButton();
        const auto open = (available || preparing) && _isVerticalLayout && _isVerticalRailVisible && !_isVerticalRailCollapsed;
        const auto showReminder = open && available && !automatic;
        const auto title = preparing ? RS_(L"SelfUpdatePreparing") : RS_(L"SelfUpdateAvailable");
        const auto titleChanged = notice.Title() != title;
        const auto wasOpen = notice.IsOpen();
        if (const auto root = notice.XamlRoot(); root && wasOpen)
        {
            const auto focused = Input::FocusManager::GetFocusedElement(root).try_as<DependencyObject>();
            if (!open)
            {
                for (auto element = focused; element; element = Media::VisualTreeHelper::GetParent(element))
                {
                    if (element == notice)
                    {
                        _FocusSidebarTerminalFallback();
                        break;
                    }
                }
            }
            else if (!showReminder && focused == remindButton)
            {
                if (!available || !installButton.Focus(FocusState::Keyboard))
                {
                    _FocusSidebarTerminalFallback();
                }
            }
        }
        notice.Title(title);
        notice.Message(version);
        installButton.IsEnabled(available);
        remindButton.Visibility(showReminder ? Visibility::Visible : Visibility::Collapsed);
        notice.IsOpen(open);
        notice.Visibility(open ? Visibility::Visible : Visibility::Collapsed);
        if (open && wasOpen && titleChanged)
        {
            if (const auto peer = Automation::Peers::FrameworkElementAutomationPeer::FromElement(notice))
            {
                peer.RaiseAutomationEvent(Automation::Peers::AutomationEvents::LiveRegionChanged);
            }
        }
    }

    bool TerminalPage::_FocusSelfUpdateNotice(const bool last)
    {
        if (!_tabStrip || !_selfUpdateInitialized)
        {
            return false;
        }
        const auto strip = winrt::get_self<implementation::TabStrip>(_tabStrip);
        const auto notice = strip->SelfUpdateNotice();
        if (!notice.IsOpen() || notice.Visibility() != Visibility::Visible)
        {
            return false;
        }
        const auto target = last ?
                                Input::FocusManager::FindLastFocusableElement(notice).try_as<Control>() :
                                Input::FocusManager::FindFirstFocusableElement(notice).try_as<Control>();
        return target && target.Focus(FocusState::Keyboard);
    }

    safe_void_coroutine TerminalPage::_SnoozeSelfUpdate()
    {
        const auto strip = winrt::get_self<implementation::TabStrip>(_tabStrip);
        const auto version = strip->SelfUpdateNotice().Message();
        const auto automatic = _settings.GlobalSettings().AutomaticallyInstallUpdates();
        auto& session = UpdateUiSession();
        const auto result = [&] {
            std::lock_guard lock{ session.mutex };
            return std::wstring_view{ version } == session.version ?
                       session.notice.Snooze(automatic, session.version, session.reminder, SaveUpdateReminder) :
                       Notice::SnoozeResult::Ignored;
        }();
        if (result == Notice::SnoozeResult::Saved)
        {
            _RefreshSelfUpdateNotice();
            session.Notify();
        }
        else if (result == Notice::SnoozeResult::SaveFailed)
        {
            if (const auto presenter = _dialogPresenter.get())
            {
                ContentDialog error;
                error.Title(box_value(RS_(L"NoticeError")));
                error.Content(box_value(RS_(L"SelfUpdateReminderSaveFailed")));
                error.CloseButtonText(RS_(L"AboutDialog/CloseButtonText"));
                co_await presenter.ShowDialog(error);
            }
        }
    }

    bool TerminalPage::_CanInstallSnoozedSelfUpdate() const
    {
        const auto automatic = _settings.GlobalSettings().AutomaticallyInstallUpdates();
        auto& session = UpdateUiSession();
        std::lock_guard lock{ session.mutex };
        return session.notice.Get() == Notice::State::Available &&
               session.notice.IsSnoozed(automatic, session.version, session.reminder);
    }

    safe_void_coroutine TerminalPage::_InstallSelfUpdate(const bool fromReminderMenu)
    {
        auto& session = UpdateUiSession();
        {
            const auto automatic = _settings.GlobalSettings().AutomaticallyInstallUpdates();
            std::lock_guard lock{ session.mutex };
            const auto source = fromReminderMenu ? Notice::InstallSource::ReminderMenu : Notice::InstallSource::Sidebar;
            if (!session.notice.BeginPreparation(source, session.notice.IsSnoozed(automatic, session.version, session.reminder)))
            {
                co_return;
            }
        }
        bool committed = false;
        auto finish = wil::scope_exit([&] {
            if (!committed)
            {
                session.notice.EndPreparation();
                session.Notify();
            }
        });
        session.Notify();
        const auto weak = get_weak();
        const auto dispatcher = Dispatcher();
        std::shared_ptr<::TerminalApp::SelfUpdate::Client> client;
        {
            std::lock_guard lock{ session.mutex };
            // A Rust context is one workflow. Consume it so cancellation or
            // failure cannot leave a terminal context cached for the next click.
            client = std::move(session.client);
        }
        auto cancel = wil::scope_exit([&] {
            if (client && !committed)
            {
                client->Cancel();
            }
        });

        bool failed = false;
        bool settingsWriteFailed = false;
        try
        {
            co_await winrt::resume_background();
            if (!client)
            {
                client = std::make_shared<::TerminalApp::SelfUpdate::Client>();
                auto version = client->Check();
                THROW_HR_IF(E_UNEXPECTED, !version);
                {
                    std::lock_guard lock{ session.mutex };
                    session.version = std::move(*version);
                }
                session.Notify();
            }
            client->Prepare();
            co_await wil::resume_foreground(dispatcher);
            const auto page = weak.get();
            if (!page || page->_windowPanesShutdown || !session.notice.IsPreparing())
            {
                co_return;
            }
            const auto presenter = page->_dialogPresenter.get();
            if (!presenter)
            {
                co_return;
            }

            const auto startupPreference = page->_settings.GlobalSettings().FirstWindowPreference();
            ::TerminalApp::SelfUpdateConfirmation confirmation{ startupPreference };
            const auto result = co_await presenter.ShowDialog(confirmation.Dialog);
            if (result != ContentDialogResult::Primary || page->_windowPanesShutdown || !session.notice.IsPreparing())
            {
                co_return;
            }

            co_await winrt::resume_background();
            client->Start();
            co_await wil::resume_foreground(dispatcher);
            if (page->_windowPanesShutdown || !session.notice.IsPreparing())
            {
                co_return;
            }
            settingsWriteFailed = !::TerminalApp::CompleteUpdateStartupChoice(
                result == ContentDialogResult::Primary, startupPreference, confirmation.Selection(),
                [](const auto preference) {
                    return winrt::Microsoft::Terminal::Settings::Model::CascadiaSettings::TryEnableStartupLayoutRestore(preference);
                },
                [&](const auto preference) {
                    // Pass the saved value to quit; the file watcher may not
                    // have applied the new settings before shutdown begins.
                    const winrt::Windows::Foundation::IInspectable quitPreference = preference ? box_value(*preference) : nullptr;
                    client->Commit();
                    committed = true;
                    page->QuitRequested.raise(nullptr, quitPreference);
                });
            failed = settingsWriteFailed;
            if (settingsWriteFailed)
            {
                client->Cancel();
            }
        }
        catch (...)
        {
            LOG_CAUGHT_EXCEPTION();
            failed = true;
        }

        if (failed)
        {
            try
            {
                co_await wil::resume_foreground(dispatcher);
                if (const auto page = weak.get(); page && !page->_windowPanesShutdown &&
                    session.notice.Get() != ::TerminalApp::SelfUpdateNoticeState::State::Dismissed)
                {
                    if (const auto presenter = page->_dialogPresenter.get())
                    {
                        ContentDialog error;
                        error.Title(box_value(RS_(L"NoticeError")));
                        error.Content(box_value(settingsWriteFailed ? RS_(L"FailedToWriteToSettings") : RS_(L"SelfUpdateFailed")));
                        error.CloseButtonText(RS_(L"AboutDialog/CloseButtonText"));
                        co_await presenter.ShowDialog(error);
                    }
                }
            }
            CATCH_LOG();
        }
    }
}
