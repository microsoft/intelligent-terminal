// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#include "precomp.h"
#include "../TerminalApp/ProgramStatusPresentation.h"
#include "../TerminalApp/PanePresentation.h"

namespace PP = Microsoft::Terminal::PanePresentation;

using namespace WEX::TestExecution;
using namespace Microsoft::Terminal::ProgramStatusPresentation;

namespace TerminalAppUnitTests
{
    class ProgramStatusPresentationTests
    {
        TEST_CLASS(ProgramStatusPresentationTests);
        TEST_METHOD(DescendantsAndUnseenResultsSurviveRootCompletion);
        TEST_METHOD(CanonicalRequestsWinWithoutClearingProgramResults);
        TEST_METHOD(CanonicalActivitySurvivesCompletionWithoutInventingProgress);
        TEST_METHOD(TabAggregationCountsPanesAndNeverAveragesJobs);
        TEST_METHOD(AcknowledgmentRemovesAttentionWithoutInventingLiveness);
        TEST_METHOD(UntrustedTextCannotOverrideChromeDirection);
        TEST_METHOD(SingleStatusUsesTheWinningFactsDescription);
        TEST_METHOD(CurrentMessagesTakePrecedenceOverTitles);
        TEST_METHOD(StatusTextAppendsMessagesWithoutResultBadges);
        TEST_METHOD(HookAndProgramArrivalOrderPreservesIndependentFacts);
        TEST_METHOD(AcknowledgedCurrentErrorRemainsVisibleUntilReplaced);
        TEST_METHOD(CurrentChildErrorSurvivesAnIdleRootWithoutOverridingWork);
        TEST_METHOD(VerticalHoverCountsReportedPanesNotTasks);
        TEST_METHOD(VerticalHoverTracksTheDescriptionSource);
        TEST_METHOD(PaneRunningUsesWinningActivity);
        TEST_METHOD(PaneVisibilityPlansAreAtomic);
        TEST_METHOD(PaneMapPreservesTopologyAndBounds);
    };

    void ProgramStatusPresentationTests::PaneRunningUsesWinningActivity()
    {
        using A = PP::Activity;
        PaneStatus status{ .observed = true, .nativeLeaseActive = true, .working = 1 };
        VERIFY_IS_TRUE(PP::Resolve(status, "", 0) == A::Working);
        status.blocked = 1;
        VERIFY_IS_TRUE(PP::Resolve(status, "Working", 3) == A::Attention);
        status.blocked = 0;
        status.canonicalInput = true;
        VERIFY_IS_TRUE(PP::Resolve(status, "Working", 1) == A::Attention);
        status.canonicalInput = false;
        status.connectionError = true;
        VERIFY_IS_TRUE(PP::Resolve(status, "", 3) == A::Error);
        status = PaneStatus{ .observed = true, .nativeLeaseActive = true, .taskState = "idle" };
        VERIFY_IS_TRUE(PP::Resolve(status, "", 3) == A::Idle);
        status.nativeLeaseActive = false;
        status.suppressLegacyProgress = true;
        VERIFY_IS_TRUE(PP::Resolve(status, "", 1) == A::Idle);
        status.suppressLegacyProgress = false;
        VERIFY_IS_TRUE(PP::Resolve(status, "", 1) == A::Working);
        VERIFY_IS_TRUE(PP::Resolve(status, "", 3) == A::Working);
        VERIFY_IS_TRUE(PP::Resolve(status, "", 2) == A::Error);
        VERIFY_IS_TRUE(PP::Resolve(status, "", 4) == A::Paused);
        VERIFY_IS_TRUE(PP::Resolve({}, "", 0) == A::None);
        VERIFY_IS_TRUE(PP::Resolve({}, "Attention", 3) == A::Attention);
        VERIFY_IS_TRUE(PP::Resolve({}, "Working", 0) == A::Working);
        status.unseenDone = 1;
        status.canonicalWorking = true;
        VERIFY_IS_TRUE(PP::Resolve(status, "", 0) == A::Working);
        status.canonicalWorking = false;
        VERIFY_IS_TRUE(PP::Resolve(status, "", 0) == A::Done);
    }

    void ProgramStatusPresentationTests::PaneVisibilityPlansAreAtomic()
    {
        using A = PP::Action;
        using H = PP::Hidden;
        std::vector<PP::Entry> panes{
            { 11, H::No, PP::Activity::Working },
            { 17, H::No, PP::Activity::Working },
            { 28, H::No, PP::Activity::Working },
            { 44, H::Manual, PP::Activity::Attention },
        };
        VERIFY_ARE_EQUAL(size_t{ 2 }, PP::Plan(panes, A::HideRunning, 0, 17));
        VERIFY_IS_TRUE(panes[0].hidden == H::RunningBatch && panes[2].hidden == H::RunningBatch);
        VERIFY_IS_TRUE(panes[1].hidden == H::No && panes[3].hidden == H::Manual);
        VERIFY_ARE_EQUAL(size_t{ 0 }, PP::Plan(panes, A::HideRunning, 0, 17));
        VERIFY_ARE_EQUAL(size_t{ 0 }, PP::Plan(panes, A::Hide, 17, 17));
        VERIFY_ARE_EQUAL(size_t{ 0 }, PP::Plan(panes, A::ShowOnly, 99, 17));
        panes[0].activity = PP::Activity::Attention;
        VERIFY_ARE_EQUAL(size_t{ 2 }, PP::Plan(panes, A::RestoreBatch, 0, 17));
        VERIFY_IS_TRUE(panes[3].hidden == H::Manual);
        VERIFY_ARE_EQUAL(size_t{ 2 }, PP::Plan(panes, A::HideRunning, 0, 17));
        VERIFY_IS_TRUE(panes[0].hidden == H::No && panes[1].hidden == H::RunningBatch);
        VERIFY_ARE_EQUAL(size_t{ 2 }, PP::Plan(panes, A::ShowOnly, 44, 11));
        VERIFY_IS_TRUE(panes[0].hidden == H::Manual && panes[3].hidden == H::No);
        VERIFY_ARE_EQUAL(size_t{ 1 }, PP::Plan(panes, A::Restore, 11, 44));
        VERIFY_ARE_EQUAL(size_t{ 2 }, PP::Plan(panes, A::RestoreAll, 0, 44));
    }

    void ProgramStatusPresentationTests::PaneMapPreservesTopologyAndBounds()
    {
        const std::vector<PP::Node> tree{ { 11 }, { 12 }, { 13 }, { 0, 1, 2, false, .5f }, { 0, 0, 3, true, .6f } };
        const auto tiles = PP::Arrange(tree, 16, 14);
        VERIFY_ARE_EQUAL(size_t{ 3 }, tiles.size());
        VERIFY_IS_TRUE((tiles[0] == PP::Tile{ 11, { 0, 0, 9, 14 } }));
        VERIFY_IS_TRUE((tiles[1] == PP::Tile{ 12, { 10, 0, 6, 7 } }));
        VERIFY_IS_TRUE((tiles[2] == PP::Tile{ 13, { 10, 8, 6, 6 } }));
        VERIFY_IS_TRUE(PP::Arrange(tree, 0, 14).empty());
        for (const auto columns : { false, true })
        {
            std::vector<PP::Node> chain{ { 1 } };
            for (uint32_t i = 2; i <= 256; ++i)
            {
                const auto child = chain.size();
                chain.push_back({ i });
                chain.push_back({ 0, child - 1, child, columns, .001f });
                if (i != 5 && i != 64 && i != 256)
                {
                    continue;
                }
                const auto dense = PP::Arrange(chain, 16, 14);
                VERIFY_ARE_EQUAL(static_cast<size_t>(i), dense.size());
                uint32_t id = 0;
                std::array<bool, 16 * 14> used{};
                for (const auto& tile : dense)
                {
                    const auto r = tile.rect;
                    VERIFY_ARE_EQUAL(++id, tile.id);
                    VERIFY_IS_TRUE(r.width > 0 && r.height > 0 && r.x >= 0 && r.y >= 0 && r.x + r.width <= 16 && r.y + r.height <= 14);
                    for (int y = r.y; y < r.y + r.height; ++y)
                    {
                        for (int x = r.x; x < r.x + r.width; ++x)
                        {
                            const auto offset = static_cast<size_t>(y * 16 + x);
                            VERIFY_IS_TRUE(i > used.size() || !used[offset]);
                            used[offset] = true;
                        }
                    }
                }
            }
        }
    }

    void ProgramStatusPresentationTests::VerticalHoverCountsReportedPanesNotTasks()
    {
        const auto label = [](Category category) -> std::wstring_view {
            switch (category)
            {
            case Category::Working:
                return L"Working";
            case Category::Error:
                return L"Error";
            case Category::Idle:
                return L"Idle";
            default:
                return L"Waiting";
            }
        };
        std::vector<PaneStatus> panes{ {}, { .observed = true } };
        VERIFY_IS_TRUE(FormatPaneCounts(panes, label).empty());
        panes.push_back({ .observed = true, .taskState = "idle" });
        panes.push_back({ .canonicalIdle = true });
        panes.push_back({ .connectionError = true });
        panes.push_back({ .observed = true, .working = 3, .blocked = 1 });
        panes.push_back({ .canonicalInput = true, .canonicalWorking = true });
        panes.push_back({ .canonicalWorking = true });
        panes.push_back({ .observed = true, .working = 2, .unseenError = 1 });
        VERIFY_ARE_EQUAL(std::wstring{ L"2 Working \u00b7 2 Waiting \u00b7 1 Error \u00b7 2 Idle" }, FormatPaneCounts(panes, label));
    }

    void ProgramStatusPresentationTests::VerticalHoverTracksTheDescriptionSource()
    {
        PaneStatus pane{ .observed = true, .working = 1, .taskState = "working", .title = L"Build", .message = L"Build" };
        const auto reduce = [&]() { return Reduce(std::span{ &pane, 1 }); };
        VERIFY_IS_TRUE(reduce().source == DescriptionSource::Message);
        pane.message.clear();
        VERIFY_IS_TRUE(reduce().source == DescriptionSource::Title);
        pane.canonicalInput = true;
        pane.inputMessage = L"Build";
        VERIFY_IS_TRUE(reduce().source == DescriptionSource::InputMessage);
        VERIFY_IS_TRUE(SameDisplayText(L" Build ", L"Build"));
        VERIFY_IS_FALSE(SameDisplayText(L"Build", L"build"));
        VERIFY_IS_FALSE(SameDisplayText(L"Build", L"Build!"));
        VERIFY_IS_FALSE(SameDisplayText(L"Build logs", L"Build  logs"));
    }

    void ProgramStatusPresentationTests::DescendantsAndUnseenResultsSurviveRootCompletion()
    {
        std::vector<PaneStatus> panes{ { .observed = true, .working = 2, .unseenDone = 1 } };
        auto result = Reduce(panes);
        VERIFY_IS_TRUE(result.category == Category::Working);
        panes[0].blocked = 1;
        result = Reduce(panes);
        VERIFY_IS_TRUE(result.category == Category::Blocked);
        VERIFY_ARE_EQUAL(1u, result.workingPanes);
        VERIFY_ARE_EQUAL(1u, result.blockedPanes);
        VERIFY_ARE_EQUAL(1u, result.completedPanes);
    }

    void ProgramStatusPresentationTests::CanonicalRequestsWinWithoutClearingProgramResults()
    {
        const std::vector<PaneStatus> panes{
            { .observed = true, .unseenError = 1 },
            { .observed = true, .working = 1 },
            { .canonicalInput = true },
        };
        const auto result = Reduce(panes);
        VERIFY_IS_TRUE(result.category == Category::InputRequest);
        VERIFY_ARE_EQUAL(1u, result.errorPanes);
        VERIFY_ARE_EQUAL(1u, result.workingPanes);
    }

    void ProgramStatusPresentationTests::TabAggregationCountsPanesAndNeverAveragesJobs()
    {
        std::vector<PaneStatus> panes{
            { .observed = true, .working = 1, .progress = 20 },
            { .observed = true, .working = 3, .progress = 80 },
        };
        VERIFY_ARE_EQUAL(2u, Reduce(panes).workingPanes);
        VERIFY_IS_FALSE(Reduce(panes).progress.has_value());
        panes.resize(1);
        VERIFY_ARE_EQUAL(20u, Reduce(panes).progress.value());
        panes[0].working = 2;
        VERIFY_IS_FALSE(Reduce(panes).progress.has_value());
        panes[0].working = 1;
        panes[0].blocked = 1;
        VERIFY_IS_FALSE(Reduce(panes).progress.has_value());
    }

    void ProgramStatusPresentationTests::CanonicalActivitySurvivesCompletionWithoutInventingProgress()
    {
        std::vector<PaneStatus> panes{
            { .observed = true, .unseenDone = 1 },
            { .canonicalWorking = true },
        };
        auto result = Reduce(panes);
        VERIFY_IS_TRUE(result.category == Category::Working);
        VERIFY_ARE_EQUAL(1u, result.workingPanes);
        VERIFY_ARE_EQUAL(1u, result.completedPanes);
        panes[0].working = 1;
        panes[0].progress = 20;
        VERIFY_IS_FALSE(Reduce(panes).progress.has_value());
        panes.resize(1);
        panes[0].canonicalWorking = true;
        VERIFY_ARE_EQUAL(1u, Reduce(panes).workingPanes);
        VERIFY_ARE_EQUAL(20u, Reduce(panes).progress.value());
        panes[0].connectionError = true;
        VERIFY_ARE_EQUAL(1u, Reduce(panes).errorPanes);
        panes[0].unseenError = 1;
        VERIFY_ARE_EQUAL(1u, Reduce(panes).errorPanes);
        VERIFY_IS_TRUE(Reduce(panes).category == Category::Error);
    }

    void ProgramStatusPresentationTests::AcknowledgmentRemovesAttentionWithoutInventingLiveness()
    {
        std::vector<PaneStatus> panes{ { .observed = true, .unseenDone = 1 } };
        VERIFY_IS_TRUE(Reduce(panes).category == Category::Done);
        panes[0].unseenDone = 0;
        VERIFY_IS_TRUE(Reduce(panes).category == Category::Idle);
        panes[0].unseenError = 1;
        VERIFY_IS_TRUE(Reduce(panes).category == Category::Error);
        panes[0].blocked = 1;
        panes[0].unseenError = 0;
        VERIFY_IS_TRUE(Reduce(panes).category == Category::Blocked);
    }

    void ProgramStatusPresentationTests::AcknowledgedCurrentErrorRemainsVisibleUntilReplaced()
    {
        PaneStatus pane{
            .observed = true,
            .unseenError = 1,
            .taskState = "error",
            .message = L"Build failed",
            .error = 1,
        };
        pane.unseenError = 0;
        auto summary = Reduce(std::span{ &pane, 1 });
        VERIFY_IS_TRUE(summary.category == Category::Error);
        VERIFY_ARE_EQUAL(1u, summary.errorPanes);
        VERIFY_ARE_EQUAL(std::wstring{ L"Build failed" }, summary.description);

        pane.error = 0;
        VERIFY_IS_TRUE(Reduce(std::span{ &pane, 1 }).category == Category::Error);

        pane.taskState = "idle";
        pane.message = L"Ready";
        summary = Reduce(std::span{ &pane, 1 });
        VERIFY_IS_TRUE(summary.category == Category::Idle);
        VERIFY_ARE_EQUAL(0u, summary.errorPanes);
        VERIFY_ARE_EQUAL(std::wstring{ L"Ready" }, summary.description);
    }

    void ProgramStatusPresentationTests::CurrentChildErrorSurvivesAnIdleRootWithoutOverridingWork()
    {
        PaneStatus pane{
            .observed = true,
            .taskState = "idle",
            .message = L"Ready",
            .error = 1,
        };
        auto summary = Reduce(std::span{ &pane, 1 });
        VERIFY_IS_TRUE(summary.category == Category::Error);
        VERIFY_IS_TRUE(summary.description.empty());

        pane.working = 1;
        pane.progress = 40;
        pane.taskState = "working";
        pane.message = L"Another task";
        summary = Reduce(std::span{ &pane, 1 });
        VERIFY_IS_TRUE(summary.category == Category::Working);
        VERIFY_IS_FALSE(summary.progress.has_value());
        VERIFY_ARE_EQUAL(std::wstring{ L"Another task" }, summary.description);

        pane.blocked = 1;
        pane.taskState = "blocked";
        VERIFY_IS_TRUE(Reduce(std::span{ &pane, 1 }).category == Category::Blocked);
        pane.canonicalInput = true;
        VERIFY_IS_TRUE(Reduce(std::span{ &pane, 1 }).category == Category::InputRequest);
    }

    void ProgramStatusPresentationTests::UntrustedTextCannotOverrideChromeDirection()
    {
        VERIFY_ARE_EQUAL(std::wstring{ L"safe.exe" }, DisplayText(L"safe\u202e.exe\u202c"));
        VERIFY_ARE_EQUAL(std::wstring{ L"abc" }, DisplayText(L"\u061ca\u200eb\u200fc\u202a\u202b\u202c\u202d\u202e\u2066\u2067\u2068\u2069"));
        VERIFY_ARE_EQUAL(std::wstring{ L"\u0645\u0631\u062d\u0628\u0627\u200c\U0001f642" }, DisplayText(L"\u0645\u0631\u062d\u0628\u0627\u200c\U0001f642"));
        VERIFY_ARE_EQUAL(std::wstring{ L"safe title" }, DisplayText(L"safe\r\n title\u2028\u2029"));
    }

    void ProgramStatusPresentationTests::SingleStatusUsesTheWinningFactsDescription()
    {
        std::vector<PaneStatus> panes{ {
            .observed = true,
            .working = 1,
            .unseenError = 1,
            .taskState = "working",
            .title = L"Running tests",
            .message = L"Detailed output",
        } };
        auto result = Reduce(panes);
        VERIFY_IS_TRUE(result.category == Category::Working);
        VERIFY_ARE_EQUAL(1u, result.errorPanes);
        VERIFY_ARE_EQUAL(std::wstring{ L"Detailed output" }, result.description);

        panes[0].canonicalInput = true;
        panes[0].inputMessage = L"Approve deployment";
        result = Reduce(panes);
        VERIFY_IS_TRUE(result.category == Category::InputRequest);
        VERIFY_ARE_EQUAL(std::wstring{ L"Approve deployment" }, result.description);
        panes[0].canonicalInput = false;
        panes[0].working = 0;
        panes[0].unseenError = 0;
        panes[0].canonicalWorking = true;
        panes[0].taskState = "done";
        result = Reduce(panes);
        VERIFY_IS_TRUE(result.category == Category::Working);
        VERIFY_IS_TRUE(result.description.empty());

        panes[0].blocked = 1;
        panes[0].taskState = "blocked";
        panes[0].blockKind = "permission";
        result = Reduce(panes);
        VERIFY_IS_TRUE(result.category == Category::Blocked);
        VERIFY_ARE_EQUAL(std::string{ "permission" }, result.blockKind);
        VERIFY_ARE_EQUAL(std::wstring{ L"Detailed output" }, result.description);
    }

    void ProgramStatusPresentationTests::CurrentMessagesTakePrecedenceOverTitles()
    {
        for (const auto& [state, category] : {
                 std::pair{ "idle", Category::Idle },
                 std::pair{ "working", Category::Working },
                 std::pair{ "blocked", Category::Blocked },
                 std::pair{ "done", Category::Done },
                 std::pair{ "error", Category::Error },
             })
        {
            PaneStatus pane{
                .observed = true,
                .working = category == Category::Working ? 1u : 0u,
                .blocked = category == Category::Blocked ? 1u : 0u,
                .unseenDone = category == Category::Done ? 1u : 0u,
                .unseenError = category == Category::Error ? 1u : 0u,
                .taskState = state,
                .title = L"Task title",
                .message = L"Current\u202e message",
            };
            const auto result = Reduce(std::span{ &pane, 1 });
            VERIFY_IS_TRUE(result.category == category);
            VERIFY_ARE_EQUAL(std::wstring{ L"Current message" }, result.description);
            pane.message.clear();
            VERIFY_ARE_EQUAL(std::wstring{ L"Task title" }, Reduce(std::span{ &pane, 1 }).description);
        }
    }

    void ProgramStatusPresentationTests::StatusTextAppendsMessagesWithoutResultBadges()
    {
        PaneStatus pane{
            .observed = true,
            .working = 1,
            .unseenDone = 1,
            .unseenError = 1,
            .taskState = "working",
            .title = L"Task title",
            .message = L"Running tests",
        };
        auto summary = Reduce(std::span{ &pane, 1 });
        VERIFY_ARE_EQUAL(std::wstring{ L"Active \u00b7 \u2068Running tests\u2069" }, FormatText(summary, L"Active"));
        pane.unseenError = 0;
        pane.progress = 40;
        summary = Reduce(std::span{ &pane, 1 });
        VERIFY_ARE_EQUAL(40u, summary.progress.value());
        VERIFY_ARE_EQUAL(std::wstring{ L"Active 40% \u00b7 \u2068Running tests\u2069" }, FormatText(summary, L"Active", L"40%"));
        pane.working = 0;
        pane.taskState = "done";
        pane.message = L"Tests passed";
        summary = Reduce(std::span{ &pane, 1 });
        VERIFY_IS_TRUE(summary.category == Category::Done);
        VERIFY_ARE_EQUAL(std::wstring{ L"Completed \u00b7 \u2068Tests passed\u2069" }, FormatText(summary, L"Completed"));
        pane.unseenDone = 0;
        summary = Reduce(std::span{ &pane, 1 });
        VERIFY_IS_TRUE(summary.category == Category::Idle);
        VERIFY_ARE_EQUAL(std::wstring{ L"Idle" }, FormatText(summary, L"Idle"));
    }

    void ProgramStatusPresentationTests::HookAndProgramArrivalOrderPreservesIndependentFacts()
    {
        for (const auto hookFirst : { false, true })
        {
            PaneStatus pane;
            const auto hook = [&]() { pane.canonicalWorking = true; };
            const auto program = [&]() {
                pane.observed = true;
                pane.unseenDone = 1;
                pane.taskState = "done";
                pane.title = L"Finished subtask";
            };
            if (hookFirst)
            {
                hook();
                program();
            }
            else
            {
                program();
                hook();
            }
            auto result = Reduce(std::span{ &pane, 1 });
            VERIFY_IS_TRUE(result.category == Category::Working);
            VERIFY_ARE_EQUAL(1u, result.completedPanes);
            VERIFY_IS_TRUE(result.description.empty());
            pane.canonicalWorking = false;
            VERIFY_IS_TRUE(Reduce(std::span{ &pane, 1 }).category == Category::Done);

            pane.working = 1;
            pane.taskState = "working";
            VERIFY_IS_TRUE(Reduce(std::span{ &pane, 1 }).category == Category::Working);
        }
    }
}
