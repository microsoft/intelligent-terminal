// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

// Keep this presentation-policy test independent of XAML and Terminal startup.
#include <Windows.h>
#include <WexTestClass.h>
#include <thread>
#include <vector>

#include "../TerminalApp/SelfUpdateNoticeState.h"

using namespace WEX::TestExecution;

namespace TerminalAppUnitTests
{
    class SelfUpdateNoticeStateTests
    {
        TEST_CLASS(SelfUpdateNoticeStateTests);

        TEST_METHOD(CheckRunsOnce);
        TEST_METHOD(OnlyAvailableCanPrepare);
        TEST_METHOD(DismissalBeforeCheckIsPermanent);
        TEST_METHOD(DismissalDuringCheckWinsLateResult);
        TEST_METHOD(DismissalDuringPreparationWinsLateResult);
        TEST_METHOD(FailedPreparationAllowsRetryUntilDismissed);
        TEST_METHOD(WindowsShareDismissalAcrossThreads);
        TEST_METHOD(OnlyOnePreparationAcrossWindows);
        TEST_METHOD(ReminderSurvivesRestartUntilExactExpiry);
        TEST_METHOD(ReminderDoesNotHideNewerVersionOrAutomaticMode);
        TEST_METHOD(DismissalDoesNotWriteOrClearReminder);
        TEST_METHOD(FailedSaveLeavesTheOfferAvailable);
        TEST_METHOD(ExplicitInstallBypassesSnoozedSidebar);
    };

    using Notice = ::TerminalApp::SelfUpdateNoticeState;
    using State = Notice::State;
    using namespace std::chrono_literals;

    namespace
    {
        thread_local Notice::UtcTime testNow{ std::chrono::sys_days{ 2026y / 12 / 17 } };
        Notice::UtcTime TestUtcNow() { return testNow; }
        constexpr auto offer = L"1.2.3.0";
        constexpr auto newerOffer = L"1.2.4.0";
    }

    void SelfUpdateNoticeStateTests::ReminderSurvivesRestartUntilExactExpiry()
    {
        testNow = std::chrono::sys_days{ 2026y / 12 / 17 };
        const auto start = testNow;
        std::optional<Notice::Reminder> persisted;
        {
            Notice process{ TestUtcNow };
            process.BeginCheck();
            process.CompleteCheck(true);
            std::optional<Notice::Reminder> current;
            VERIFY_IS_TRUE(process.Snooze(false, offer, current, [&](const auto& record) {
                persisted = record;
                return true;
            }) == Notice::SnoozeResult::Saved);
            VERIFY_IS_TRUE(process.IsSnoozed(false, offer, current));
        }

        Notice restarted{ TestUtcNow };
        restarted.BeginCheck();
        restarted.CompleteCheck(true);
        testNow = start + std::chrono::days{ 30 } - 1ms;
        VERIFY_IS_TRUE(restarted.IsSnoozed(false, offer, persisted));
        testNow += 1ms;
        VERIFY_IS_FALSE(restarted.IsSnoozed(false, offer, persisted));
        testNow += 1ms;
        VERIFY_IS_FALSE(restarted.IsSnoozed(false, offer, persisted));
    }

    void SelfUpdateNoticeStateTests::ReminderDoesNotHideNewerVersionOrAutomaticMode()
    {
        Notice process{ TestUtcNow };
        process.BeginCheck();
        process.CompleteCheck(true);
        std::optional<Notice::Reminder> reminder{ Notice::Reminder{ offer, testNow + 24h } };
        VERIFY_IS_TRUE(process.IsSnoozed(false, offer, reminder));
        VERIFY_IS_FALSE(process.IsSnoozed(false, newerOffer, reminder));
        VERIFY_IS_FALSE(process.IsSnoozed(true, offer, reminder));
        bool triedToSave = false;
        VERIFY_IS_TRUE(process.Snooze(true, newerOffer, reminder, [&](const auto&) {
            triedToSave = true;
            return true;
        }) == Notice::SnoozeResult::Ignored);
        VERIFY_IS_FALSE(triedToSave);
        reminder->expires = {};
        VERIFY_IS_FALSE(process.IsSnoozed(false, offer, reminder));
    }

    void SelfUpdateNoticeStateTests::DismissalDoesNotWriteOrClearReminder()
    {
        Notice process{ TestUtcNow };
        process.BeginCheck();
        process.CompleteCheck(true);
        std::optional<Notice::Reminder> persisted{ Notice::Reminder{ offer, testNow + 24h } };
        process.Dismiss();
        VERIFY_IS_TRUE(process.Get() == State::Dismissed);
        VERIFY_IS_TRUE(process.Snooze(false, newerOffer, persisted, [](const auto&) {
            VERIFY_FAIL(L"Dismissed notice must not write a reminder.");
            return true;
        }) == Notice::SnoozeResult::Ignored);

        Notice restarted{ TestUtcNow };
        restarted.BeginCheck();
        restarted.CompleteCheck(true);
        VERIFY_IS_TRUE(restarted.Get() == State::Available);
        VERIFY_IS_TRUE(restarted.IsSnoozed(false, offer, persisted));
        VERIFY_IS_FALSE(restarted.IsSnoozed(false, newerOffer, persisted));
    }

    void SelfUpdateNoticeStateTests::FailedSaveLeavesTheOfferAvailable()
    {
        Notice process{ TestUtcNow };
        process.BeginCheck();
        process.CompleteCheck(true);
        std::optional<Notice::Reminder> reminder;
        VERIFY_IS_TRUE(process.Snooze(false, offer, reminder, [](const auto&) {
            return false;
        }) == Notice::SnoozeResult::SaveFailed);
        VERIFY_IS_FALSE(process.IsSnoozed(false, offer, reminder));
        VERIFY_IS_TRUE(process.BeginPreparation());
    }

    void SelfUpdateNoticeStateTests::ExplicitInstallBypassesSnoozedSidebar()
    {
        using Source = Notice::InstallSource;
        Notice process{ TestUtcNow };
        process.BeginCheck();
        process.CompleteCheck(true);
        const std::optional<Notice::Reminder> reminder{ Notice::Reminder{ offer, testNow + 24h } };

        const auto manualSnoozed = process.IsSnoozed(false, offer, reminder);
        VERIFY_IS_FALSE(process.BeginPreparation(Source::Sidebar, manualSnoozed));
        VERIFY_IS_TRUE(process.BeginPreparation(Source::ReminderMenu, manualSnoozed));
        VERIFY_IS_TRUE(process.Get() == State::PreparingFromReminderMenu);
        VERIFY_IS_TRUE(process.IsPreparing());
        VERIFY_IS_FALSE(process.BeginPreparation(Source::ReminderMenu, manualSnoozed));
        process.EndPreparation();
        VERIFY_IS_TRUE(process.IsSnoozed(false, offer, reminder));
        VERIFY_IS_FALSE(process.BeginPreparation(Source::Sidebar, manualSnoozed));
        const auto automaticSnoozed = process.IsSnoozed(true, offer, reminder);
        VERIFY_IS_FALSE(process.BeginPreparation(Source::ReminderMenu, automaticSnoozed));
        VERIFY_IS_TRUE(process.BeginPreparation(Source::Sidebar, automaticSnoozed));
        process.EndPreparation();
        VERIFY_IS_TRUE(process.BeginPreparation(Source::ReminderMenu, manualSnoozed));
        process.Dismiss();
        process.EndPreparation();
        VERIFY_IS_FALSE(process.IsPreparing());
        VERIFY_IS_FALSE(process.BeginPreparation(Source::ReminderMenu, manualSnoozed));
    }

    void SelfUpdateNoticeStateTests::CheckRunsOnce()
    {
        Notice notice;
        VERIFY_IS_TRUE(notice.BeginCheck());
        VERIFY_IS_FALSE(notice.BeginCheck());
        notice.CompleteCheck(false);
        VERIFY_IS_TRUE(notice.Get() == State::Unavailable);
        VERIFY_IS_FALSE(notice.BeginCheck());
    }

    void SelfUpdateNoticeStateTests::OnlyAvailableCanPrepare()
    {
        Notice notice;
        VERIFY_IS_FALSE(notice.BeginPreparation());
        VERIFY_IS_TRUE(notice.BeginCheck());
        VERIFY_IS_FALSE(notice.BeginPreparation());
        notice.CompleteCheck(true);
        VERIFY_IS_TRUE(notice.BeginPreparation());
        VERIFY_IS_FALSE(notice.BeginPreparation());
    }

    void SelfUpdateNoticeStateTests::DismissalBeforeCheckIsPermanent()
    {
        Notice notice;
        notice.Dismiss();
        VERIFY_IS_TRUE(notice.Get() == State::Dismissed);
        VERIFY_IS_FALSE(notice.BeginCheck());
        notice.CompleteCheck(true);
        notice.EndPreparation();
        VERIFY_IS_TRUE(notice.Get() == State::Dismissed);
        VERIFY_IS_FALSE(notice.BeginPreparation());
    }

    void SelfUpdateNoticeStateTests::DismissalDuringCheckWinsLateResult()
    {
        Notice notice;
        VERIFY_IS_TRUE(notice.BeginCheck());
        notice.Dismiss();
        notice.CompleteCheck(true);
        VERIFY_IS_TRUE(notice.Get() == State::Dismissed);
        VERIFY_IS_FALSE(notice.BeginPreparation());
    }

    void SelfUpdateNoticeStateTests::DismissalDuringPreparationWinsLateResult()
    {
        Notice notice;
        notice.BeginCheck();
        notice.CompleteCheck(true);
        VERIFY_IS_TRUE(notice.BeginPreparation());
        notice.Dismiss();
        notice.EndPreparation();
        notice.CompleteCheck(true);
        VERIFY_IS_TRUE(notice.Get() == State::Dismissed);
        VERIFY_IS_FALSE(notice.BeginPreparation());
    }

    void SelfUpdateNoticeStateTests::FailedPreparationAllowsRetryUntilDismissed()
    {
        Notice notice;
        notice.BeginCheck();
        notice.CompleteCheck(true);
        VERIFY_IS_TRUE(notice.BeginPreparation());
        notice.EndPreparation();
        VERIFY_IS_TRUE(notice.BeginPreparation());
        notice.EndPreparation();
        notice.Dismiss();
        VERIFY_IS_FALSE(notice.BeginPreparation());
    }

    void SelfUpdateNoticeStateTests::WindowsShareDismissalAcrossThreads()
    {
        Notice processState;
        processState.BeginCheck();
        std::thread firstWindow{ [&] { processState.Dismiss(); } };
        firstWindow.join();
        std::thread secondWindow{ [&] { processState.CompleteCheck(true); } };
        secondWindow.join();
        VERIFY_IS_TRUE(processState.Get() == State::Dismissed);
        VERIFY_IS_FALSE(processState.BeginCheck());
    }

    void SelfUpdateNoticeStateTests::OnlyOnePreparationAcrossWindows()
    {
        Notice processState;
        processState.BeginCheck();
        processState.CompleteCheck(true);
        std::atomic<size_t> preparations{};
        std::vector<std::thread> windows;
        for (size_t i = 0; i < 16; ++i)
        {
            windows.emplace_back([&] {
                if (processState.BeginPreparation())
                {
                    ++preparations;
                }
            });
        }
        for (auto& window : windows)
        {
            window.join();
        }
        VERIFY_ARE_EQUAL(size_t{ 1 }, preparations.load());
    }
}
