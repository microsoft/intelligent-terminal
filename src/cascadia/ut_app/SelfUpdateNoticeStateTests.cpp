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
    };

    using Notice = ::TerminalApp::SelfUpdateNoticeState;
    using State = Notice::State;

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
