// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#include "precomp.h"

#include "../TerminalApp/SharedWta.h"

#include <type_traits>
#include <utility>

using namespace WEX::Logging;
using namespace WEX::TestExecution;
using namespace WEX::Common;
using namespace winrt::TerminalApp::implementation;

static_assert(std::is_nothrow_default_constructible_v<SharedWtaLease>);
static_assert(std::is_nothrow_move_constructible_v<SharedWtaLease>);
static_assert(std::is_nothrow_move_assignable_v<SharedWtaLease>);
static_assert(std::is_nothrow_destructible_v<SharedWtaLease>);
static_assert(!std::is_copy_constructible_v<SharedWtaLease>);
static_assert(!std::is_copy_assignable_v<SharedWtaLease>);
static_assert(!std::is_convertible_v<SharedWtaLease, bool>);
static_assert(noexcept(static_cast<bool>(std::declval<const SharedWtaLease&>())));
static_assert(noexcept(std::declval<SharedWtaLease&>().Reset()));
static_assert(noexcept(std::declval<SharedWtaLease&>().Retire()));

namespace TerminalAppUnitTests
{
    namespace
    {
        struct SuspendedProcessCallState
        {
            HANDLE resumedThread{ nullptr };
            HANDLE unregisteredWait{ nullptr };
            HANDLE unregisterCompletionEvent{ nullptr };
            HANDLE terminatedProcess{ nullptr };
            UINT exitCode{ 0 };
        };

        thread_local SuspendedProcessCallState* suspendedProcessCallState{ nullptr };

        struct ProcessRetirementCallState
        {
            HANDLE process{ nullptr };
            std::array<DWORD, 2> waitResults{};
            size_t waitResultCount{ 0 };
            size_t waitResultIndex{ 0 };
            std::vector<std::string> calls;
            std::vector<DWORD> waitTimeouts;
            BOOL terminateResult{ TRUE };
            UINT exitCode{ 0 };
        };

        thread_local ProcessRetirementCallState* processRetirementCallState{ nullptr };

        thread_local int systemShutdownMetric{ 0 };
        thread_local size_t systemShutdownQueries{ 0 };
        thread_local std::vector<std::wstring> processCreationAttempts;

        int WINAPI ReadSystemShutdownMetric(const int metric)
        {
            VERIFY_ARE_EQUAL(SM_SHUTTINGDOWN, metric);
            return systemShutdownMetric;
        }

        int WINAPI BeginShutdownAfterFirstMetric(const int metric)
        {
            VERIFY_ARE_EQUAL(SM_SHUTTINGDOWN, metric);
            return systemShutdownQueries++ == 0 ? 0 : 1;
        }

        BOOL WINAPI RecordProcessCreationFailure(
            LPCWSTR, LPWSTR commandline, SECURITY_ATTRIBUTES*, SECURITY_ATTRIBUTES*,
            BOOL, DWORD, LPVOID, LPCWSTR, STARTUPINFOW*, PROCESS_INFORMATION*)
        {
            processCreationAttempts.emplace_back(commandline);
            SetLastError(ERROR_FILE_NOT_FOUND);
            return FALSE;
        }

        BOOL WINAPI RecordHookWorker(
            LPCWSTR application, LPWSTR commandline, SECURITY_ATTRIBUTES*, SECURITY_ATTRIBUTES*,
            BOOL inheritHandles, DWORD flags, LPVOID environment, LPCWSTR, STARTUPINFOW* startup, PROCESS_INFORMATION*)
        {
            VERIFY_ARE_EQUAL(std::wstring{ L"C:\\Test Package\\wta.exe" }, std::wstring{ application });
            VERIFY_IS_FALSE(inheritHandles);
            VERIFY_ARE_EQUAL(static_cast<DWORD>(CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT), flags);
            VERIFY_IS_NOT_NULL(environment);
            std::wstring_view path;
            std::wstring_view profile;
            for (auto current = static_cast<const wchar_t*>(environment); *current;)
            {
                const std::wstring_view entry{ current };
                if (_wcsnicmp(current, L"PATH=", 5) == 0)
                {
                    path = entry.substr(5);
                }
                else if (_wcsnicmp(current, L"CODEX_HOME=", 11) == 0)
                {
                    profile = entry.substr(11);
                }
                current += entry.size() + 1;
            }
            const auto refreshed = wil::TryGetEnvironmentVariableW<std::wstring>(L"PATH");
            VERIFY_IS_TRUE(refreshed.starts_with(L"C:\\SessionOnly;"));
            const auto expected = refreshed + L";" + wil::TryGetEnvironmentVariableW<std::wstring>(L"LOCALAPPDATA") +
                                  L"\\Microsoft\\WinGet\\Links;" + wil::TryGetEnvironmentVariableW<std::wstring>(L"APPDATA") + L"\\npm";
            VERIFY_IS_TRUE(path == expected);
            VERIFY_ARE_EQUAL(std::wstring_view{ L"C:\\Test Profile\\Codex" }, profile);
            VERIFY_ARE_EQUAL(static_cast<DWORD>(STARTF_USESHOWWINDOW), startup->dwFlags);
            VERIFY_ARE_EQUAL(static_cast<WORD>(SW_HIDE), startup->wShowWindow);
            processCreationAttempts.emplace_back(commandline);
            return TRUE;
        }

        DWORD WINAPI ResumeThreadFailure(const HANDLE thread)
        {
            suspendedProcessCallState->resumedThread = thread;
            return static_cast<DWORD>(-1);
        }

        BOOL WINAPI RecordUnregisterWait(const HANDLE wait, const HANDLE completionEvent)
        {
            suspendedProcessCallState->unregisteredWait = wait;
            suspendedProcessCallState->unregisterCompletionEvent = completionEvent;
            return TRUE;
        }

        BOOL WINAPI RecordTerminateProcess(const HANDLE process, const UINT exitCode)
        {
            suspendedProcessCallState->terminatedProcess = process;
            suspendedProcessCallState->exitCode = exitCode;
            return TRUE;
        }

        DWORD WINAPI ScriptProcessWait(const HANDLE process, const DWORD timeout)
        {
            auto& state = *processRetirementCallState;
            state.calls.emplace_back("wait");
            state.process = process;
            state.waitTimeouts.emplace_back(timeout);
            if (state.waitResultIndex >= state.waitResultCount)
            {
                return WAIT_FAILED;
            }
            const auto result = state.waitResults[state.waitResultIndex++];
            if (result == WAIT_FAILED)
            {
                SetLastError(ERROR_INVALID_HANDLE);
            }
            return result;
        }

        BOOL WINAPI ScriptProcessTerminate(const HANDLE process, const UINT exitCode)
        {
            auto& state = *processRetirementCallState;
            state.calls.emplace_back("terminate");
            state.process = process;
            state.exitCode = exitCode;
            if (!state.terminateResult)
            {
                SetLastError(ERROR_ACCESS_DENIED);
            }
            return state.terminateResult;
        }
    }

    struct GenerationTestObject :
        winrt::implements<GenerationTestObject, winrt::Windows::Foundation::IStringable>
    {
        explicit GenerationTestObject(winrt::hstring value) :
            _value{ std::move(value) }
        {
        }

        winrt::hstring ToString() const
        {
            return _value;
        }

    private:
        winrt::hstring _value;
    };

    class SharedWtaTests
    {
        TEST_CLASS(SharedWtaTests);

        TEST_METHOD(EmptyLeaseOperationsAreNoOps);
        TEST_METHOD(FailedAcquireDoesNotOwnReferences);
        TEST_METHOD(KeepRunningLeaseDoesNotSpawnMaster);
        TEST_METHOD(KeepRunningLeaseOutlivesLastPane);
        TEST_METHOD(LastPaneAndRetirementLeaveMasterRunning);
        TEST_METHOD(HeadlessServiceDoesNotRequirePaneOwnership);
        TEST_METHOD(StatusPollingCannotRestartExhaustedService);
        TEST_METHOD(PolicyDisableSignalsAndStopsService);
        TEST_METHOD(ProcessShutdownCannotBeReenabled);
        TEST_METHOD(HookWorkersAreProcessScopedAcrossMasterRestarts);
        TEST_METHOD(HookWorkerFailurePreservesMasterFallback);
        TEST_METHOD(SystemShutdownBlocksServiceLaunches);
        TEST_METHOD(SystemShutdownDuringLaunchPreparationDoesNotCreateProcess);
        TEST_METHOD(CanceledSystemShutdownAllowsServiceReuse);
        TEST_METHOD(SystemShutdownSuppressesUnexpectedExitRecovery);
        TEST_METHOD(NormalUnexpectedExitAttemptsRecovery);
        TEST_METHOD(ShutdownEnvironmentCannotBeOverridden);
        TEST_METHOD(LeaseMovePreservesActiveOwnership);
        TEST_METHOD(RepeatedResetCannotReleaseSiblingLease);
        TEST_METHOD(LeaseDestructionReleasesOwnReference);
        TEST_METHOD(LeaseMoveAssignmentReleasesPreviousOwner);
        TEST_METHOD(LeaseMoveAssignmentPreservesRetiringState);
        TEST_METHOD(LeaseSelfMovePreservesOwnership);
        TEST_METHOD(RetirementConsumesActiveLeaseAndRetainsReference);
        TEST_METHOD(RetiringLeaseDoesNotStopServiceRecovery);
        TEST_METHOD(ActiveSiblingStillAllowsBoundedCrashRecovery);
        TEST_METHOD(CreationRollbackDuringUnwindPreservesSibling);
        TEST_METHOD(FailedAcquirePreservesActiveAndRetiringReferences);
        TEST_METHOD(GraceCompletionAndReplacementAcquisitionPreserveOwnership);
        TEST_METHOD(OverlappingRetirementsExpireOutOfOrder);
        TEST_METHOD(RecoveryRemainsBoundedAcrossPaneReplacement);
        TEST_METHOD(EmptyEnvironmentOverridesInheritParent);
        TEST_METHOD(ValidEnvironmentOverridesCloneAndReplace);
        TEST_METHOD(MixedInvalidEnvironmentOverridesFail);
        TEST_METHOD(AcceptsValidEnvironmentOverride);
        TEST_METHOD(RejectsEmptyEnvironmentName);
        TEST_METHOD(RejectsEqualsInEnvironmentName);
        TEST_METHOD(RejectsEmbeddedNullInEnvironmentName);
        TEST_METHOD(RejectsEmbeddedNullInEnvironmentValue);
        TEST_METHOD(ResumeFailureCleansUpSuspendedProcess);
        TEST_METHOD(RestartWaitsForRetiredProcessBeforeContinuing);
        TEST_METHOD(RestartTimeoutTerminatesThenReapsRetiredProcess);
        TEST_METHOD(RestartWaitFailureTerminatesThenReapsRetiredProcess);
        TEST_METHOD(RestartFailsWhenForcedProcessReapTimesOut);
        TEST_METHOD(StaleWaitCallbackCannotClaimReplacementWithReusedPid);
        TEST_METHOD(RetiredWaitCallbackCannotClaimAfterCleanup);
        TEST_METHOD(CurrentUnexpectedExitWithRetainedRefsRespawnsOnce);
        TEST_METHOD(UnexpectedExitWithoutRecoveryConditionsDoesNotRespawn);
        TEST_METHOD(DeliberateOrStaleExitDoesNotRespawn);
        TEST_METHOD(RecoveryReplacementExitDoesNotLoop);
        TEST_METHOD(AllScopeRetirementJoinsSameRequest);
        TEST_METHOD(LiveSettingsObjectSharesGeneration);
        TEST_METHOD(LaterSettingsObjectGetsNewGenerationAfterValueReuse);
        TEST_METHOD(DistinctAllScopeRequestsRemainDistinct);
        TEST_METHOD(TabScopeRetirementIsNeverDeduplicated);
        TEST_METHOD(RetirementActionIsClaimedOnce);
        TEST_METHOD(TimedOutSettingsRetirementKeepsRestartClaimableAcrossPages);
        TEST_METHOD(TimedOutRestartRetirementKeepsRestartClaimableAcrossPages);
        TEST_METHOD(CompletedRetirementHistoryIsBounded);
        TEST_METHOD(ExpiredRetirementRequestCanRegisterAgain);
        TEST_METHOD(CloseSupersedesPendingRebuild);
        TEST_METHOD(RestartSuppressionClearsBeforeReopen);
        TEST_METHOD(RepeatedRestartRequestsAreCoalescedOnCompletion);

        static SharedWtaLease _AcquireLease(SharedWta& owner)
        {
            // Exercise the production accounting without spawning a master
            // or touching the process singleton.
            std::lock_guard lock{ owner._mtx };
            owner._serviceRequested = true;
            return owner._AcquireLeaseLocked();
        }
    };

    void SharedWtaTests::EmptyLeaseOperationsAreNoOps()
    {
        SharedWtaLease lease;
        VERIFY_IS_FALSE(static_cast<bool>(lease));
        lease.Reset();
        lease.Retire();
        SharedWtaLease moved{ std::move(lease) };
        VERIFY_IS_FALSE(static_cast<bool>(lease));
        VERIFY_IS_FALSE(static_cast<bool>(moved));
        moved.Reset();
        moved.Retire();
    }

    void SharedWtaTests::FailedAcquireDoesNotOwnReferences()
    {
        SharedWta owner;
        VERIFY_IS_FALSE(static_cast<bool>(owner.AcquirePane(L"")));
        VERIFY_ARE_EQUAL(size_t{ 0 }, owner._refCount);
        VERIFY_ARE_EQUAL(size_t{ 0 }, owner._activeRefCount);

        owner._spawnSuppressed = true;
        VERIFY_IS_FALSE(static_cast<bool>(owner.AcquirePane(L"unused-wta.exe")));
        VERIFY_ARE_EQUAL(size_t{ 0 }, owner._refCount);
        VERIFY_ARE_EQUAL(size_t{ 0 }, owner._activeRefCount);
        VERIFY_IS_FALSE(owner.IsRunning());
    }

    void SharedWtaTests::KeepRunningLeaseDoesNotSpawnMaster()
    {
        SharedWta owner;
        VERIFY_IS_FALSE(static_cast<bool>(owner.AcquireKeepRunningLease()));
        VERIFY_ARE_EQUAL(size_t{ 0 }, owner._refCount);
        VERIFY_IS_FALSE(owner.IsRunning());
    }

    void SharedWtaTests::KeepRunningLeaseOutlivesLastPane()
    {
        SharedWta owner;
        auto pane = _AcquireLease(owner);
        auto kept = owner.AcquireKeepRunningLease();
        VERIFY_IS_TRUE(static_cast<bool>(kept));
        VERIFY_ARE_EQUAL(size_t{ 2 }, owner._refCount);
        pane.Reset();
        VERIFY_ARE_EQUAL(size_t{ 1 }, owner._refCount);
        VERIFY_ARE_EQUAL(size_t{ 1 }, owner._activeRefCount);
        kept.Reset();
        VERIFY_ARE_EQUAL(size_t{ 0 }, owner._refCount);
        VERIFY_ARE_EQUAL(size_t{ 0 }, owner._activeRefCount);
    }

    void SharedWtaTests::LastPaneAndRetirementLeaveMasterRunning()
    {
        SharedWta owner;
        // A signaled event stands in for the owned process without launching
        // an agent, registering a wait callback, or touching the singleton.
        owner._process.reset(CreateEventW(nullptr, TRUE, TRUE, nullptr));
        VERIFY_IS_TRUE(owner._process.is_valid());
        auto pane = _AcquireLease(owner);
        auto retiring = pane._TakeForRetirement();
        retiring.Reset();
        VERIFY_ARE_EQUAL(size_t{ 0 }, owner._refCount);
        VERIFY_ARE_EQUAL(size_t{ 0 }, owner._activeRefCount);
        VERIFY_IS_TRUE(owner.IsRunning());
        VERIFY_IS_TRUE(owner._serviceRequested);

        auto replacement = _AcquireLease(owner);
        replacement.Reset();
        VERIFY_IS_TRUE(owner.IsRunning());
    }

    void SharedWtaTests::HeadlessServiceDoesNotRequirePaneOwnership()
    {
        SharedWta owner;
        owner._process.reset(CreateEventW(nullptr, TRUE, TRUE, nullptr));
        VERIFY_IS_TRUE(owner.EnsureStarted(L"unused-wta.exe"));
        VERIFY_ARE_EQUAL(size_t{ 0 }, owner._refCount);
        VERIFY_ARE_EQUAL(size_t{ 0 }, owner._activeRefCount);
        VERIFY_IS_TRUE(owner._serviceRequested);
        owner._unexpectedExitRecovery.Arm(7);
        VERIFY_IS_TRUE(owner._unexpectedExitRecovery.ShouldRespawn(7, owner._serviceRequested, false, true));
    }

    void SharedWtaTests::StatusPollingCannotRestartExhaustedService()
    {
        SharedWta owner;
        VERIFY_IS_TRUE(owner.CanStart());
        owner._spawnSuppressed = true;
        VERIFY_IS_FALSE(owner.CanStart());
        owner._spawnSuppressed = false;
        owner._serviceRequested = true;
        owner._cachedWtaPath = L"previous-wta.exe";
        VERIFY_IS_FALSE(owner.CanStart());
        VERIFY_IS_FALSE(owner.EnsureStarted(L"unused-wta.exe"));
        VERIFY_IS_FALSE(owner.EnsureStarted(L"unused-wta.exe"));
        VERIFY_ARE_EQUAL(std::wstring{ L"previous-wta.exe" }, owner._cachedWtaPath);
        VERIFY_ARE_EQUAL(details::ProcessWaitGenerationTracker::Generation{ 0 }, owner._waitGeneration.Current());
    }

    void SharedWtaTests::PolicyDisableSignalsAndStopsService()
    {
        SharedWta owner;
        owner._process.reset(CreateEventW(nullptr, TRUE, TRUE, nullptr));
        owner._shutdownEvent.reset(CreateEventW(nullptr, TRUE, FALSE, nullptr));
        wil::unique_handle observer;
        VERIFY_IS_TRUE(DuplicateHandle(GetCurrentProcess(), owner._shutdownEvent.get(), GetCurrentProcess(), observer.put(), 0, FALSE, DUPLICATE_SAME_ACCESS));
        auto pane = _AcquireLease(owner);
        owner.SetEnabled(false);
        VERIFY_ARE_EQUAL(DWORD{ WAIT_OBJECT_0 }, WaitForSingleObject(observer.get(), 0));
        VERIFY_IS_FALSE(owner.IsRunning());
        VERIFY_IS_FALSE(owner._serviceRequested);
        VERIFY_IS_FALSE(owner.CanStart());
        VERIFY_IS_FALSE(owner.EnsureStarted(L"unused-wta.exe"));
        VERIFY_IS_FALSE(static_cast<bool>(owner.AcquirePane(L"unused-wta.exe")));
        VERIFY_IS_FALSE(owner.Restart());
        VERIFY_ARE_EQUAL(size_t{ 1 }, owner._refCount);
        pane.Reset();
        owner.SetEnabled(true);
        VERIFY_IS_TRUE(owner._serviceEnabled);
        VERIFY_IS_FALSE(owner._shuttingDown);
        VERIFY_IS_FALSE(owner.IsRunning());
        VERIFY_IS_TRUE(owner.CanStart());
    }

    void SharedWtaTests::ProcessShutdownCannotBeReenabled()
    {
        SharedWta owner;
        owner._process.reset(CreateEventW(nullptr, TRUE, TRUE, nullptr));
        auto pane = _AcquireLease(owner);
        owner.Shutdown();
        owner.Shutdown();
        owner.SetEnabled(true);
        VERIFY_IS_FALSE(owner.IsRunning());
        VERIFY_IS_FALSE(owner._serviceRequested);
        VERIFY_IS_FALSE(owner.CanStart());
        VERIFY_IS_FALSE(owner.EnsureStarted(L"unused-wta.exe"));
        VERIFY_IS_FALSE(owner.Restart(L"unused-wta.exe", {}));
        pane.Reset();
        VERIFY_ARE_EQUAL(size_t{ 0 }, owner._refCount);
    }

    void SharedWtaTests::HookWorkersAreProcessScopedAcrossMasterRestarts()
    {
        const auto originalPath = wil::TryGetEnvironmentVariableW<std::wstring>(L"PATH");
        const auto originalProfile = wil::TryGetEnvironmentVariableW<std::wstring>(L"CODEX_HOME");
        const auto restore = wil::scope_exit([&]() {
            LOG_IF_WIN32_BOOL_FALSE(SetEnvironmentVariableW(L"PATH", originalPath.empty() ? nullptr : originalPath.c_str()));
            LOG_IF_WIN32_BOOL_FALSE(SetEnvironmentVariableW(L"CODEX_HOME", originalProfile.empty() ? nullptr : originalProfile.c_str()));
        });
        VERIFY_WIN32_BOOL_SUCCEEDED(SetEnvironmentVariableW(L"PATH", L"C:\\SessionOnly"));
        VERIFY_WIN32_BOOL_SUCCEEDED(SetEnvironmentVariableW(L"CODEX_HOME", L"C:\\Test Profile\\Codex"));

        SharedWta owner;
        owner._createProcess = RecordProcessCreationFailure;
        owner._getSystemMetrics = ReadSystemShutdownMetric;
        systemShutdownMetric = 0;
        processCreationAttempts.clear();
        const std::wstring path{ L"C:\\Test Package\\wta.exe" };
        FILETIME creation{}, exit{}, kernel{}, user{};
        VERIFY_IS_TRUE(GetProcessTimes(GetCurrentProcess(), &creation, &exit, &kernel, &user));
        ULARGE_INTEGER start{};
        start.LowPart = creation.dwLowDateTime;
        start.HighPart = creation.dwHighDateTime;
        const auto identity = L" --owner-pid " + std::to_wstring(GetCurrentProcessId()) +
                              L" --owner-start " + std::to_wstring(start.QuadPart);
        const std::wstring settingsPath{ L"C:\\Test Package\\settings.json" };
        owner.HookLifecycle.Dispatch(true, path, L"copilot,codex", false, settingsPath, RecordHookWorker);
        owner.HookLifecycle.Dispatch(true, path, L"copilot,codex", true, settingsPath, RecordHookWorker);
        VERIFY_IS_FALSE(owner.EnsureStarted(path));
        owner._cachedWtaPath = path;
        VERIFY_IS_FALSE(owner.Restart());
        owner.SetEnabled(false);
        VERIFY_ARE_EQUAL(size_t{ 3 }, processCreationAttempts.size());
        VERIFY_ARE_EQUAL(L"\"" + path + L"\" hooks lifecycle --action startup" + identity + L" --allowed-agent-ids=copilot,codex --no-session-management --host-settings-path \"" + settingsPath + L"\"",
                         processCreationAttempts[0]);
        for (size_t i = 1; i < 3; ++i)
        {
            VERIFY_IS_TRUE(processCreationAttempts[i].find(L"--master") != std::wstring::npos);
            VERIFY_IS_TRUE(processCreationAttempts[i].find(L"--detached-hook-lifecycle") != std::wstring::npos);
        }

        // Unlike the one-time startup, turning Sessions on must start a worker
        // even when a Sessions-off startup worker already ran. The same worker
        // completes recovery before it prepares the servicing continuation.
        owner.HookLifecycle.DispatchSessionsEnabled(path, L"copilot", settingsPath, RecordHookWorker);
        VERIFY_ARE_EQUAL(size_t{ 4 }, processCreationAttempts.size());
        const auto enableCommand = L"\"" + path + L"\" hooks lifecycle --action startup" + identity +
                                   L" --allowed-agent-ids=copilot --settings-path \"" + settingsPath + L"\"";
        const auto prefix = enableCommand + L" --servicing-event ";
        VERIFY_IS_TRUE(processCreationAttempts[3].starts_with(prefix));
        const auto event = processCreationAttempts[3].substr(prefix.size());
        wil::unique_handle signal{ OpenEventW(SYNCHRONIZE, FALSE, event.c_str()) };
        VERIFY_IS_NOT_NULL(signal.get());
        VERIFY_ARE_EQUAL(static_cast<DWORD>(WAIT_TIMEOUT), WaitForSingleObject(signal.get(), 0));

        // Another settings reconciliation may still run, but must not arm a
        // second executor.
        owner.HookLifecycle.DispatchSessionsEnabled(path, L"copilot", settingsPath, RecordHookWorker);
        VERIFY_ARE_EQUAL(size_t{ 5 }, processCreationAttempts.size());
        VERIFY_ARE_EQUAL(enableCommand, processCreationAttempts[4]);
        VERIFY_ARE_EQUAL(static_cast<DWORD>(WAIT_TIMEOUT), WaitForSingleObject(signal.get(), 0));

        // The recorder never spawns a listener. Even so, a servicing close
        // signals without waiting, and ordinary cleanup retains the full
        // current provider allowlist.
        VERIFY_WIN32_BOOL_SUCCEEDED(SetEnvironmentVariableW(L"PATH", L"C:\\SessionOnly"));
        owner.HookLifecycle.Dispatch(false, path, L"copilot,claude,codex", true, settingsPath, RecordHookWorker, true);
        VERIFY_ARE_EQUAL(static_cast<DWORD>(WAIT_OBJECT_0), WaitForSingleObject(signal.get(), 0));
        owner.HookLifecycle.Dispatch(false, path, L"", false, settingsPath, RecordHookWorker);
        owner.HookLifecycle.Dispatch(true, path, L"", false, settingsPath, RecordHookWorker);
        owner.HookLifecycle.DispatchSessionsEnabled(path, L"copilot", settingsPath, RecordHookWorker);
        owner.Shutdown();
        VERIFY_ARE_EQUAL(size_t{ 6 }, processCreationAttempts.size());
        VERIFY_ARE_EQUAL(L"\"" + path + L"\" hooks lifecycle --action shutdown" + identity + L" --allowed-agent-ids=copilot,claude,codex --host-settings-path \"" + settingsPath + L"\"",
                         processCreationAttempts[5]);

        processCreationAttempts.clear();
        WtaHookLifecycle ordinaryExit;
        ordinaryExit.Dispatch(true, path, L"copilot", true, settingsPath, RecordHookWorker);
        VERIFY_ARE_EQUAL(size_t{ 1 }, processCreationAttempts.size());
        const auto normalPrefix = L"\"" + path + L"\" hooks lifecycle --action startup" + identity +
                                  L" --allowed-agent-ids=copilot --host-settings-path \"" + settingsPath + L"\" --servicing-event ";
        VERIFY_IS_TRUE(processCreationAttempts[0].starts_with(normalPrefix));
        const auto ordinaryEvent = processCreationAttempts[0].substr(normalPrefix.size());
        wil::unique_handle ordinarySignal{ OpenEventW(SYNCHRONIZE, FALSE, ordinaryEvent.c_str()) };
        VERIFY_IS_NOT_NULL(ordinarySignal.get());
        ordinaryExit.Dispatch(false, path, L"copilot", true, settingsPath, RecordHookWorker);
        VERIFY_ARE_EQUAL(static_cast<DWORD>(WAIT_TIMEOUT), WaitForSingleObject(ordinarySignal.get(), 0));
    }

    void SharedWtaTests::HookWorkerFailurePreservesMasterFallback()
    {
        SharedWta owner;
        owner._createProcess = RecordProcessCreationFailure;
        owner._getSystemMetrics = ReadSystemShutdownMetric;
        systemShutdownMetric = 0;
        processCreationAttempts.clear();
        const std::wstring settingsPath{ L"C:\\Test Package\\settings.json" };
        owner.HookLifecycle.Dispatch(true, L"missing.exe", L"", true, settingsPath, RecordProcessCreationFailure);
        VERIFY_IS_FALSE(owner.EnsureStarted(L"missing.exe"));
        owner.HookLifecycle.Dispatch(false, L"missing.exe", L"", false, {}, RecordProcessCreationFailure);
        owner.HookLifecycle.Dispatch(false, L"missing.exe", L"", false, {}, RecordProcessCreationFailure);
        VERIFY_ARE_EQUAL(size_t{ 3 }, processCreationAttempts.size());
        VERIFY_IS_TRUE(processCreationAttempts[0].find(L" --host-settings-path \"" + settingsPath + L"\" --servicing-event ") != std::wstring::npos);
        VERIFY_IS_TRUE(processCreationAttempts[0].find(L"--no-session-management") == std::wstring::npos);
        VERIFY_IS_TRUE(processCreationAttempts[1].find(L"--master") != std::wstring::npos);
        VERIFY_IS_TRUE(processCreationAttempts[1].find(L"--detached-hook-lifecycle") == std::wstring::npos);
        VERIFY_IS_TRUE(processCreationAttempts[2].find(L"--action shutdown") != std::wstring::npos);
    }

    void SharedWtaTests::SystemShutdownBlocksServiceLaunches()
    {
        SharedWta owner;
        owner._getSystemMetrics = ReadSystemShutdownMetric;
        owner._createProcess = RecordProcessCreationFailure;
        processCreationAttempts.clear();
        systemShutdownMetric = 1;
        VERIFY_IS_FALSE(owner.CanStart());
        VERIFY_IS_FALSE(owner.EnsureStarted(L"unused-wta.exe"));
        VERIFY_IS_FALSE(static_cast<bool>(owner.AcquirePane(L"unused-wta.exe")));
        VERIFY_IS_FALSE(owner.Restart(L"unused-wta.exe", {}));
        owner._cachedWtaPath = L"cached-wta.exe";
        VERIFY_IS_FALSE(owner.Restart());
        // Cover the final boundary independently of public entry-point guards.
        VERIFY_IS_FALSE(owner._SpawnLocked(L"unused-wta.exe", {}, {}));
        VERIFY_IS_TRUE(owner._masterPipeName.empty());
        VERIFY_IS_FALSE(owner._serviceRequested);
        VERIFY_IS_FALSE(owner._shuttingDown);
        VERIFY_ARE_EQUAL(size_t{ 0 }, owner._refCount);
        VERIFY_ARE_EQUAL(details::ProcessWaitGenerationTracker::Generation{ 0 }, owner._waitGeneration.Current());
        VERIFY_IS_TRUE(processCreationAttempts.empty());
    }

    void SharedWtaTests::SystemShutdownDuringLaunchPreparationDoesNotCreateProcess()
    {
        SharedWta owner;
        owner._getSystemMetrics = BeginShutdownAfterFirstMetric;
        owner._createProcess = RecordProcessCreationFailure;
        systemShutdownQueries = 0;
        processCreationAttempts.clear();
        owner._serviceRequested = true;
        VERIFY_IS_FALSE(owner._SpawnLocked(L"unused-wta.exe", {}, {}));
        VERIFY_IS_TRUE(systemShutdownQueries >= 2);
        VERIFY_IS_TRUE(processCreationAttempts.empty());
        VERIFY_IS_FALSE(owner._serviceRequested);
        VERIFY_IS_FALSE(owner.IsRunning());
    }

    void SharedWtaTests::CanceledSystemShutdownAllowsServiceReuse()
    {
        SharedWta owner;
        owner._getSystemMetrics = ReadSystemShutdownMetric;
        systemShutdownMetric = 1;
        VERIFY_IS_FALSE(owner.EnsureStarted(L"unused-wta.exe"));
        systemShutdownMetric = 0;
        VERIFY_IS_TRUE(owner.CanStart());
        VERIFY_IS_FALSE(owner._shuttingDown);
        // Reuse a stand-in process: no agent, COM activation, or real shutdown.
        owner._process.reset(CreateEventW(nullptr, TRUE, TRUE, nullptr));
        VERIFY_IS_TRUE(owner.EnsureStarted(L"unused-wta.exe"));
        auto pane = owner.AcquirePane(L"unused-wta.exe");
        VERIFY_IS_TRUE(static_cast<bool>(pane));
        VERIFY_IS_TRUE(owner.IsRunning());
        VERIFY_IS_TRUE(owner._serviceRequested);
        pane.Reset();
    }

    void SharedWtaTests::SystemShutdownSuppressesUnexpectedExitRecovery()
    {
        SharedWta owner;
        owner._getSystemMetrics = ReadSystemShutdownMetric;
        owner._createProcess = RecordProcessCreationFailure;
        processCreationAttempts.clear();
        systemShutdownMetric = 1;
        owner._process.reset(CreateEventW(nullptr, TRUE, TRUE, nullptr));
        owner._serviceRequested = true;
        owner._cachedWtaPath = L"unused-wta.exe";
        const auto generation = owner._waitGeneration.Register(123);
        owner._unexpectedExitRecovery.Arm(generation);
        owner._OnProcessExited(generation);
        VERIFY_IS_FALSE(owner.IsRunning());
        VERIFY_IS_TRUE(processCreationAttempts.empty());
        VERIFY_IS_TRUE(owner._masterPipeName.empty());
        VERIFY_ARE_EQUAL(details::ProcessWaitGenerationTracker::Generation{ 0 }, owner._waitGeneration.Current());
        VERIFY_IS_FALSE(owner._unexpectedExitRecovery.ShouldRespawn(generation, true, false, true));

        // A canceled shutdown must not strand ordinary session listing/history
        // requests behind the exhausted-recovery gate.
        systemShutdownMetric = 0;
        VERIFY_IS_TRUE(owner.CanStart());
        VERIFY_IS_FALSE(owner.EnsureStarted(L"unused-wta.exe"));
        VERIFY_ARE_EQUAL(size_t{ 1 }, processCreationAttempts.size());
        VERIFY_IS_TRUE(processCreationAttempts.front().find(L"--master") != std::wstring::npos);
    }

    void SharedWtaTests::NormalUnexpectedExitAttemptsRecovery()
    {
        SharedWta owner;
        owner._getSystemMetrics = ReadSystemShutdownMetric;
        owner._createProcess = RecordProcessCreationFailure;
        systemShutdownMetric = 0;
        processCreationAttempts.clear();
        owner._process.reset(CreateEventW(nullptr, TRUE, TRUE, nullptr));
        owner._serviceRequested = true;
        owner._cachedWtaPath = L"unused-wta.exe";
        const auto generation = owner._waitGeneration.Register(123);
        owner._unexpectedExitRecovery.Arm(generation);
        owner._OnProcessExited(generation);
        // Positive control: the same callback reaches CreateProcess outside
        // shutdown. The stub fails the launch, so no child or agent is created.
        VERIFY_ARE_EQUAL(size_t{ 1 }, processCreationAttempts.size());
        VERIFY_IS_TRUE(processCreationAttempts.front().find(L"--master") != std::wstring::npos);
        VERIFY_IS_FALSE(owner.CanStart());
        VERIFY_IS_FALSE(owner.EnsureStarted(L"unused-wta.exe"));
        VERIFY_ARE_EQUAL(size_t{ 1 }, processCreationAttempts.size());
    }

    void SharedWtaTests::ShutdownEnvironmentCannotBeOverridden()
    {
        const std::array overrides{
            std::pair{ std::wstring{ L"wta_master_shutdown_event" }, std::wstring{ L"stale-event" } },
            std::pair{ std::wstring{ L"WTA_MASTER_GENERATION" }, std::wstring{ L"999" } },
        };
        const auto block = details::BuildMasterEnvironmentBlock(overrides, 7, L"owned-event");
        VERIFY_IS_TRUE(block.has_value());
        size_t shutdownEvents = 0;
        for (const wchar_t* current = block->data(); *current;)
        {
            const std::wstring_view entry{ current };
            const auto separator = entry.find(L'=');
            const auto name = entry.substr(0, separator);
            if (_wcsicmp(std::wstring{ name }.c_str(), L"WTA_MASTER_SHUTDOWN_EVENT") == 0)
            {
                ++shutdownEvents;
                VERIFY_ARE_EQUAL(std::wstring_view{ L"WTA_MASTER_SHUTDOWN_EVENT=owned-event" }, entry);
            }
            if (name == L"WTA_MASTER_GENERATION")
            {
                VERIFY_ARE_EQUAL(std::wstring_view{ L"WTA_MASTER_GENERATION=7" }, entry);
            }
            current += entry.size() + 1;
        }
        VERIFY_ARE_EQUAL(size_t{ 1 }, shutdownEvents);
    }

    void SharedWtaTests::LeaseMovePreservesActiveOwnership()
    {
        SharedWta owner;
        auto source = _AcquireLease(owner);
        VERIFY_IS_TRUE(static_cast<bool>(source));
        VERIFY_ARE_EQUAL(size_t{ 1 }, owner._refCount);
        VERIFY_ARE_EQUAL(size_t{ 1 }, owner._activeRefCount);

        SharedWtaLease destination{ std::move(source) };
        source.Reset();
        source.Retire();
        VERIFY_IS_FALSE(static_cast<bool>(source));
        VERIFY_IS_TRUE(static_cast<bool>(destination));
        VERIFY_ARE_EQUAL(size_t{ 1 }, owner._refCount);
        VERIFY_ARE_EQUAL(size_t{ 1 }, owner._activeRefCount);

        destination.Reset();
        VERIFY_ARE_EQUAL(size_t{ 0 }, owner._refCount);
        VERIFY_ARE_EQUAL(size_t{ 0 }, owner._activeRefCount);
    }

    void SharedWtaTests::RepeatedResetCannotReleaseSiblingLease()
    {
        SharedWta owner;
        auto first = _AcquireLease(owner);
        auto sibling = _AcquireLease(owner);
        VERIFY_ARE_EQUAL(size_t{ 2 }, owner._refCount);
        VERIFY_ARE_EQUAL(size_t{ 2 }, owner._activeRefCount);

        first.Reset();
        first.Reset();
        first.Retire();
        VERIFY_IS_FALSE(static_cast<bool>(first));
        VERIFY_IS_TRUE(static_cast<bool>(sibling));
        VERIFY_ARE_EQUAL(size_t{ 1 }, owner._refCount);
        VERIFY_ARE_EQUAL(size_t{ 1 }, owner._activeRefCount);

        sibling.Reset();
        VERIFY_ARE_EQUAL(size_t{ 0 }, owner._refCount);
        VERIFY_ARE_EQUAL(size_t{ 0 }, owner._activeRefCount);
    }

    void SharedWtaTests::LeaseDestructionReleasesOwnReference()
    {
        SharedWta owner;
        auto sibling = _AcquireLease(owner);
        {
            auto lease = _AcquireLease(owner);
            VERIFY_IS_TRUE(static_cast<bool>(lease));
            VERIFY_ARE_EQUAL(size_t{ 2 }, owner._refCount);
        }
        VERIFY_IS_TRUE(static_cast<bool>(sibling));
        VERIFY_ARE_EQUAL(size_t{ 1 }, owner._refCount);
        VERIFY_ARE_EQUAL(size_t{ 1 }, owner._activeRefCount);
    }

    void SharedWtaTests::LeaseMoveAssignmentReleasesPreviousOwner()
    {
        SharedWta firstOwner;
        SharedWta secondOwner;
        auto destination = _AcquireLease(firstOwner);
        auto source = _AcquireLease(secondOwner);

        destination = std::move(source);
        VERIFY_IS_FALSE(static_cast<bool>(source));
        VERIFY_IS_TRUE(static_cast<bool>(destination));
        VERIFY_ARE_EQUAL(size_t{ 0 }, firstOwner._refCount);
        VERIFY_ARE_EQUAL(size_t{ 0 }, firstOwner._activeRefCount);
        VERIFY_ARE_EQUAL(size_t{ 1 }, secondOwner._refCount);
        VERIFY_ARE_EQUAL(size_t{ 1 }, secondOwner._activeRefCount);

        destination = SharedWtaLease{};
        VERIFY_IS_FALSE(static_cast<bool>(destination));
        VERIFY_ARE_EQUAL(size_t{ 0 }, secondOwner._refCount);
        VERIFY_ARE_EQUAL(size_t{ 0 }, secondOwner._activeRefCount);
    }

    void SharedWtaTests::LeaseSelfMovePreservesOwnership()
    {
        SharedWta owner;
        auto lease = _AcquireLease(owner);
        auto& alias = lease;
        lease = std::move(alias);

        VERIFY_IS_TRUE(static_cast<bool>(lease));
        VERIFY_ARE_EQUAL(size_t{ 1 }, owner._refCount);
        VERIFY_ARE_EQUAL(size_t{ 1 }, owner._activeRefCount);
    }

    void SharedWtaTests::LeaseMoveAssignmentPreservesRetiringState()
    {
        SharedWta owner;
        auto destination = _AcquireLease(owner);
        auto source = _AcquireLease(owner);
        auto retiring = source._TakeForRetirement();

        destination = std::move(retiring);
        VERIFY_IS_FALSE(static_cast<bool>(retiring));
        VERIFY_IS_TRUE(static_cast<bool>(destination));
        VERIFY_ARE_EQUAL(size_t{ 1 }, owner._refCount);
        VERIFY_ARE_EQUAL(size_t{ 0 }, owner._activeRefCount);

        destination.Reset();
        VERIFY_ARE_EQUAL(size_t{ 0 }, owner._refCount);
        VERIFY_ARE_EQUAL(size_t{ 0 }, owner._activeRefCount);
    }

    void SharedWtaTests::RetirementConsumesActiveLeaseAndRetainsReference()
    {
        SharedWta owner;
        auto lease = _AcquireLease(owner);
        auto sibling = _AcquireLease(owner);
        {
            // Capture the exact ownership transition used before scheduling
            // the grace timer, then expire it deterministically at scope exit.
            auto retiring = lease._TakeForRetirement();
            VERIFY_IS_FALSE(static_cast<bool>(lease));
            VERIFY_IS_TRUE(static_cast<bool>(retiring));
            VERIFY_ARE_EQUAL(size_t{ 2 }, owner._refCount);
            VERIFY_ARE_EQUAL(size_t{ 1 }, owner._activeRefCount);

            lease.Reset();
            lease.Retire();
            auto retained = retiring._TakeForRetirement();
            VERIFY_IS_FALSE(static_cast<bool>(retiring));
            VERIFY_IS_TRUE(static_cast<bool>(retained));
            VERIFY_ARE_EQUAL(size_t{ 2 }, owner._refCount);
            VERIFY_ARE_EQUAL(size_t{ 1 }, owner._activeRefCount);
        }
        VERIFY_IS_TRUE(static_cast<bool>(sibling));
        VERIFY_ARE_EQUAL(size_t{ 1 }, owner._refCount);
        VERIFY_ARE_EQUAL(size_t{ 1 }, owner._activeRefCount);
    }

    void SharedWtaTests::RetiringLeaseDoesNotStopServiceRecovery()
    {
        SharedWta owner;
        auto lease = _AcquireLease(owner);
        auto retiring = lease._TakeForRetirement();
        VERIFY_ARE_EQUAL(size_t{ 1 }, owner._refCount);
        VERIFY_ARE_EQUAL(size_t{ 0 }, owner._activeRefCount);

        owner._unexpectedExitRecovery.Arm(7);
        VERIFY_IS_TRUE(owner._unexpectedExitRecovery.ShouldRespawn(7, owner._serviceRequested, false, true));

        retiring.Reset();
        retiring.Reset();
        VERIFY_ARE_EQUAL(size_t{ 0 }, owner._refCount);
        VERIFY_ARE_EQUAL(size_t{ 0 }, owner._activeRefCount);
    }

    void SharedWtaTests::ActiveSiblingStillAllowsBoundedCrashRecovery()
    {
        SharedWta owner;
        auto first = _AcquireLease(owner);
        auto retiring = first._TakeForRetirement();
        auto active = _AcquireLease(owner);
        SharedWtaLease transferred{ std::move(active) };
        VERIFY_IS_TRUE(static_cast<bool>(transferred));
        VERIFY_ARE_EQUAL(size_t{ 2 }, owner._refCount);
        VERIFY_ARE_EQUAL(size_t{ 1 }, owner._activeRefCount);

        owner._unexpectedExitRecovery.Arm(7);
        VERIFY_IS_TRUE(owner._unexpectedExitRecovery.ShouldRespawn(7, owner._serviceRequested, false, true));
        VERIFY_IS_FALSE(owner._unexpectedExitRecovery.ShouldRespawn(7, owner._serviceRequested, false, true));

        transferred.Reset();
        VERIFY_ARE_EQUAL(size_t{ 1 }, owner._refCount);
        VERIFY_ARE_EQUAL(size_t{ 0 }, owner._activeRefCount);
        owner._unexpectedExitRecovery.Arm(8);
        VERIFY_IS_TRUE(owner._unexpectedExitRecovery.ShouldRespawn(8, owner._serviceRequested, false, true));
    }

    void SharedWtaTests::CreationRollbackDuringUnwindPreservesSibling()
    {
        SharedWta owner;
        auto sibling = _AcquireLease(owner);
        const auto create = [&]() {
            auto acquired = _AcquireLease(owner);
            SharedWtaLease creatingPane{ std::move(acquired) };
            THROW_HR(E_ABORT);
        };

        VERIFY_THROWS(create(), wil::ResultException);
        VERIFY_IS_TRUE(static_cast<bool>(sibling));
        VERIFY_ARE_EQUAL(size_t{ 1 }, owner._refCount);
        VERIFY_ARE_EQUAL(size_t{ 1 }, owner._activeRefCount);
        sibling.Reset();
        VERIFY_ARE_EQUAL(size_t{ 0 }, owner._refCount);
        VERIFY_ARE_EQUAL(size_t{ 0 }, owner._activeRefCount);
    }

    void SharedWtaTests::FailedAcquirePreservesActiveAndRetiringReferences()
    {
        SharedWta owner;
        auto active = _AcquireLease(owner);
        auto closing = _AcquireLease(owner);
        auto retiring = closing._TakeForRetirement();
        auto failed = owner.AcquirePane(L"");
        failed.Reset();
        failed.Retire();
        owner._spawnSuppressed = true;
        failed = owner.AcquirePane(L"unused-wta.exe");
        failed.Reset();
        failed.Retire();

        VERIFY_IS_FALSE(static_cast<bool>(failed));
        VERIFY_IS_TRUE(static_cast<bool>(active));
        VERIFY_IS_TRUE(static_cast<bool>(retiring));
        VERIFY_ARE_EQUAL(size_t{ 2 }, owner._refCount);
        VERIFY_ARE_EQUAL(size_t{ 1 }, owner._activeRefCount);
        VERIFY_IS_FALSE(owner.IsRunning());
    }

    void SharedWtaTests::GraceCompletionAndReplacementAcquisitionPreserveOwnership()
    {
        // Exercise both serialized outcomes of grace completion racing with
        // replacement acquisition, without starting the real grace timer.
        for (const bool expireFirst : { false, true })
        {
            SharedWta owner;
            auto closing = _AcquireLease(owner);
            auto retiring = closing._TakeForRetirement();
            if (expireFirst)
            {
                retiring.Reset();
                VERIFY_ARE_EQUAL(size_t{ 0 }, owner._refCount);
            }
            auto replacement = _AcquireLease(owner);
            retiring.Reset();
            retiring.Reset();
            closing.Retire();
            VERIFY_IS_TRUE(static_cast<bool>(replacement));
            VERIFY_ARE_EQUAL(size_t{ 1 }, owner._refCount);
            VERIFY_ARE_EQUAL(size_t{ 1 }, owner._activeRefCount);

            owner._unexpectedExitRecovery.Arm(9);
            VERIFY_IS_TRUE(owner._unexpectedExitRecovery.ShouldRespawn(9, owner._serviceRequested, false, true));
            replacement.Reset();
            VERIFY_ARE_EQUAL(size_t{ 0 }, owner._refCount);
            VERIFY_ARE_EQUAL(size_t{ 0 }, owner._activeRefCount);
        }
    }

    void SharedWtaTests::OverlappingRetirementsExpireOutOfOrder()
    {
        SharedWta owner;
        auto first = _AcquireLease(owner);
        auto firstRetiring = first._TakeForRetirement();
        auto second = _AcquireLease(owner);
        auto secondRetiring = second._TakeForRetirement();
        auto third = _AcquireLease(owner);
        auto thirdRetiring = third._TakeForRetirement();
        VERIFY_ARE_EQUAL(size_t{ 3 }, owner._refCount);
        VERIFY_ARE_EQUAL(size_t{ 0 }, owner._activeRefCount);

        secondRetiring.Reset();
        firstRetiring.Reset();
        secondRetiring.Reset();
        VERIFY_IS_TRUE(static_cast<bool>(thirdRetiring));
        VERIFY_ARE_EQUAL(size_t{ 1 }, owner._refCount);
        VERIFY_ARE_EQUAL(size_t{ 0 }, owner._activeRefCount);
        owner._unexpectedExitRecovery.Arm(10);
        VERIFY_IS_TRUE(owner._unexpectedExitRecovery.ShouldRespawn(10, owner._serviceRequested, false, true));

        thirdRetiring.Reset();
        VERIFY_ARE_EQUAL(size_t{ 0 }, owner._refCount);
        VERIFY_ARE_EQUAL(size_t{ 0 }, owner._activeRefCount);
    }

    void SharedWtaTests::RecoveryRemainsBoundedAcrossPaneReplacement()
    {
        SharedWta owner;
        auto closing = _AcquireLease(owner);
        auto retiring = closing._TakeForRetirement();
        owner._unexpectedExitRecovery.Arm(10);
        VERIFY_IS_TRUE(owner._unexpectedExitRecovery.ShouldRespawn(10, owner._serviceRequested, false, true));

        auto replacement = _AcquireLease(owner);
        VERIFY_IS_TRUE(static_cast<bool>(replacement));
        VERIFY_ARE_EQUAL(size_t{ 2 }, owner._refCount);
        VERIFY_ARE_EQUAL(size_t{ 1 }, owner._activeRefCount);
        VERIFY_IS_FALSE(owner._unexpectedExitRecovery.ShouldRespawn(10, owner._serviceRequested, false, true));

        owner._unexpectedExitRecovery.Arm(11);
        retiring.Reset();
        VERIFY_IS_FALSE(owner._unexpectedExitRecovery.ShouldRespawn(10, owner._serviceRequested, false, true));
        VERIFY_IS_TRUE(owner._unexpectedExitRecovery.ShouldRespawn(11, owner._serviceRequested, false, true));
        VERIFY_IS_FALSE(owner._unexpectedExitRecovery.ShouldRespawn(11, owner._serviceRequested, false, true));
    }

    void SharedWtaTests::EmptyEnvironmentOverridesInheritParent()
    {
        const auto block = details::BuildEnvironmentBlock({});

        VERIFY_IS_TRUE(block.has_value());
        VERIFY_IS_TRUE(block->empty());
    }

    void SharedWtaTests::ValidEnvironmentOverridesCloneAndReplace()
    {
        const std::array overrides{
            std::pair{ std::wstring{ L"PATH" }, std::wstring{ L"WTA_SHARED_WTA_TEST_OVERRIDE=debug" } },
        };

        const auto block = details::BuildEnvironmentBlock(overrides);

        VERIFY_IS_TRUE(block.has_value());
        VERIFY_IS_FALSE(block->empty());
        VERIFY_IS_GREATER_THAN_OR_EQUAL(block->size(), size_t{ 2 });
        VERIFY_ARE_EQUAL(L'\0', (*block)[block->size() - 1]);
        VERIFY_ARE_EQUAL(L'\0', (*block)[block->size() - 2]);

        size_t pathEntries = 0;
        bool foundInheritedEntry = false;
        for (const wchar_t* current = block->data(); *current;)
        {
            const std::wstring_view entry{ current };
            const auto separator = entry.find(L'=', entry.starts_with(L'=') ? 1 : 0);
            const auto name = separator == std::wstring_view::npos ? entry : entry.substr(0, separator);
            if (_wcsicmp(std::wstring{ name }.c_str(), L"PATH") == 0)
            {
                ++pathEntries;
                VERIFY_ARE_EQUAL(std::wstring_view{ L"PATH=WTA_SHARED_WTA_TEST_OVERRIDE=debug" }, entry);
            }
            else
            {
                foundInheritedEntry = true;
            }
            current += entry.size() + 1;
        }
        VERIFY_ARE_EQUAL(size_t{ 1 }, pathEntries);
        VERIFY_IS_TRUE(foundInheritedEntry);
    }

    void SharedWtaTests::MixedInvalidEnvironmentOverridesFail()
    {
        const std::array invalidNameOverrides{
            std::pair{ std::wstring{ L"WTA_LOG" }, std::wstring{ L"debug" } },
            std::pair{ std::wstring{}, std::wstring{ L"value" } },
        };
        VERIFY_IS_FALSE(details::BuildEnvironmentBlock(invalidNameOverrides).has_value());

        constexpr wchar_t invalidValue[]{ L't', L'r', L'a', L'c', L'e', L'\0', L'j', L'u', L'n', L'k' };
        const std::array invalidValueOverrides{
            std::pair{ std::wstring{ L"WTA_LOG" }, std::wstring{ L"debug" } },
            std::pair{ std::wstring{ L"RUST_LOG" }, std::wstring{ invalidValue, std::size(invalidValue) } },
        };
        VERIFY_IS_FALSE(details::BuildEnvironmentBlock(invalidValueOverrides).has_value());
    }

    void SharedWtaTests::AcceptsValidEnvironmentOverride()
    {
        VERIFY_IS_TRUE(details::IsValidEnvironmentOverride(L"WTA_LOG", L"debug=verbose"));
        VERIFY_IS_TRUE(details::IsValidEnvironmentOverride(L"WTA_LOG", L""));
    }

    void SharedWtaTests::RejectsEmptyEnvironmentName()
    {
        VERIFY_IS_FALSE(details::IsValidEnvironmentOverride(L"", L"value"));
    }

    void SharedWtaTests::RejectsEqualsInEnvironmentName()
    {
        VERIFY_IS_FALSE(details::IsValidEnvironmentOverride(L"WTA=LOG", L"value"));
        VERIFY_IS_FALSE(details::IsValidEnvironmentOverride(L"=C:", L"value"));
    }

    void SharedWtaTests::RejectsEmbeddedNullInEnvironmentName()
    {
        constexpr wchar_t name[]{ L'W', L'T', L'A', L'\0', L'L', L'O', L'G' };
        VERIFY_IS_FALSE(details::IsValidEnvironmentOverride(std::wstring_view{ name, std::size(name) }, L"value"));
    }

    void SharedWtaTests::RejectsEmbeddedNullInEnvironmentValue()
    {
        constexpr wchar_t value[]{ L'd', L'e', L'b', L'u', L'g', L'\0', L't', L'r', L'a', L'c', L'e' };
        VERIFY_IS_FALSE(details::IsValidEnvironmentOverride(L"WTA_LOG", std::wstring_view{ value, std::size(value) }));
    }

    void SharedWtaTests::ResumeFailureCleansUpSuspendedProcess()
    {
        const auto thread = reinterpret_cast<HANDLE>(static_cast<uintptr_t>(1));
        const auto process = reinterpret_cast<HANDLE>(static_cast<uintptr_t>(2));
        HANDLE wait = reinterpret_cast<HANDLE>(static_cast<uintptr_t>(3));
        SuspendedProcessCallState callState;
        suspendedProcessCallState = &callState;
        const auto resetCallState = wil::scope_exit([]() noexcept { suspendedProcessCallState = nullptr; });

        const details::SuspendedProcessOperations operations{
            &ResumeThreadFailure,
            &RecordUnregisterWait,
            &RecordTerminateProcess,
        };

        VERIFY_IS_FALSE(details::ResumeSuspendedProcess(thread, process, wait, operations));
        VERIFY_IS_NULL(wait);
        VERIFY_ARE_EQUAL(thread, callState.resumedThread);
        VERIFY_ARE_EQUAL(reinterpret_cast<HANDLE>(static_cast<uintptr_t>(3)), callState.unregisteredWait);
        VERIFY_IS_NULL(callState.unregisterCompletionEvent);
        VERIFY_ARE_EQUAL(process, callState.terminatedProcess);
        VERIFY_ARE_EQUAL(UINT{ 1 }, callState.exitCode);
    }

    void SharedWtaTests::RestartWaitsForRetiredProcessBeforeContinuing()
    {
        const auto process = reinterpret_cast<HANDLE>(static_cast<uintptr_t>(4));
        ProcessRetirementCallState callState{
            .waitResults = { WAIT_OBJECT_0 },
            .waitResultCount = 1,
        };
        processRetirementCallState = &callState;
        const auto resetCallState = wil::scope_exit([]() noexcept { processRetirementCallState = nullptr; });
        const details::ProcessRetirementOperations operations{
            &ScriptProcessWait,
            &ScriptProcessTerminate,
        };

        VERIFY_IS_TRUE(details::EnsureProcessExitedBeforeRestart(process, 42, 3000, 5000, operations));
        VERIFY_ARE_EQUAL(process, callState.process);
        VERIFY_ARE_EQUAL(size_t{ 1 }, callState.calls.size());
        VERIFY_ARE_EQUAL(std::string{ "wait" }, callState.calls[0]);
        VERIFY_ARE_EQUAL(size_t{ 1 }, callState.waitTimeouts.size());
        VERIFY_ARE_EQUAL(DWORD{ 3000 }, callState.waitTimeouts[0]);
    }

    void SharedWtaTests::RestartTimeoutTerminatesThenReapsRetiredProcess()
    {
        const auto process = reinterpret_cast<HANDLE>(static_cast<uintptr_t>(5));
        ProcessRetirementCallState callState{
            .waitResults = { WAIT_TIMEOUT, WAIT_OBJECT_0 },
            .waitResultCount = 2,
        };
        processRetirementCallState = &callState;
        const auto resetCallState = wil::scope_exit([]() noexcept { processRetirementCallState = nullptr; });
        const details::ProcessRetirementOperations operations{
            &ScriptProcessWait,
            &ScriptProcessTerminate,
        };

        VERIFY_IS_TRUE(details::EnsureProcessExitedBeforeRestart(process, 43, 3000, 5000, operations));
        VERIFY_ARE_EQUAL(size_t{ 3 }, callState.calls.size());
        VERIFY_ARE_EQUAL(std::string{ "wait" }, callState.calls[0]);
        VERIFY_ARE_EQUAL(std::string{ "terminate" }, callState.calls[1]);
        VERIFY_ARE_EQUAL(std::string{ "wait" }, callState.calls[2]);
        VERIFY_ARE_EQUAL(size_t{ 2 }, callState.waitTimeouts.size());
        VERIFY_ARE_EQUAL(DWORD{ 3000 }, callState.waitTimeouts[0]);
        VERIFY_ARE_EQUAL(DWORD{ 5000 }, callState.waitTimeouts[1]);
        VERIFY_ARE_EQUAL(UINT{ 1 }, callState.exitCode);
    }

    void SharedWtaTests::RestartWaitFailureTerminatesThenReapsRetiredProcess()
    {
        const auto process = reinterpret_cast<HANDLE>(static_cast<uintptr_t>(6));
        ProcessRetirementCallState callState{
            .waitResults = { WAIT_FAILED, WAIT_OBJECT_0 },
            .waitResultCount = 2,
        };
        processRetirementCallState = &callState;
        const auto resetCallState = wil::scope_exit([]() noexcept { processRetirementCallState = nullptr; });
        const details::ProcessRetirementOperations operations{
            &ScriptProcessWait,
            &ScriptProcessTerminate,
        };

        VERIFY_IS_TRUE(details::EnsureProcessExitedBeforeRestart(process, 44, 3000, 5000, operations));
        VERIFY_ARE_EQUAL(size_t{ 3 }, callState.calls.size());
        VERIFY_ARE_EQUAL(std::string{ "wait" }, callState.calls[0]);
        VERIFY_ARE_EQUAL(std::string{ "terminate" }, callState.calls[1]);
        VERIFY_ARE_EQUAL(std::string{ "wait" }, callState.calls[2]);
    }

    void SharedWtaTests::RestartFailsWhenForcedProcessReapTimesOut()
    {
        const auto process = reinterpret_cast<HANDLE>(static_cast<uintptr_t>(7));
        ProcessRetirementCallState callState{
            .waitResults = { WAIT_TIMEOUT, WAIT_TIMEOUT },
            .waitResultCount = 2,
        };
        processRetirementCallState = &callState;
        const auto resetCallState = wil::scope_exit([]() noexcept { processRetirementCallState = nullptr; });
        const details::ProcessRetirementOperations operations{
            &ScriptProcessWait,
            &ScriptProcessTerminate,
        };

        VERIFY_IS_FALSE(details::EnsureProcessExitedBeforeRestart(process, 45, 3000, 5000, operations));
        VERIFY_ARE_EQUAL(size_t{ 3 }, callState.calls.size());
        VERIFY_ARE_EQUAL(std::string{ "wait" }, callState.calls[0]);
        VERIFY_ARE_EQUAL(std::string{ "terminate" }, callState.calls[1]);
        VERIFY_ARE_EQUAL(std::string{ "wait" }, callState.calls[2]);
    }

    void SharedWtaTests::StaleWaitCallbackCannotClaimReplacementWithReusedPid()
    {
        details::ProcessWaitGenerationTracker tracker;
        constexpr DWORD reusedPid{ 46 };

        const auto staleGeneration = tracker.Register(reusedPid);
        tracker.Retire();
        const auto replacementGeneration = tracker.Register(reusedPid);

        VERIFY_ARE_NOT_EQUAL(staleGeneration, replacementGeneration);
        VERIFY_IS_FALSE(tracker.Claim(staleGeneration).has_value());
        VERIFY_ARE_EQUAL(replacementGeneration, tracker.Current());

        const auto replacementPid = tracker.Claim(replacementGeneration);
        VERIFY_IS_TRUE(replacementPid.has_value());
        VERIFY_ARE_EQUAL(reusedPid, *replacementPid);
        VERIFY_ARE_EQUAL(details::ProcessWaitGenerationTracker::Generation{ 0 }, tracker.Current());
    }

    void SharedWtaTests::RetiredWaitCallbackCannotClaimAfterCleanup()
    {
        details::ProcessWaitGenerationTracker tracker;
        const auto retiredGeneration = tracker.Register(47);

        tracker.Retire();

        VERIFY_IS_FALSE(tracker.Claim(retiredGeneration).has_value());
        VERIFY_ARE_EQUAL(details::ProcessWaitGenerationTracker::Generation{ 0 }, tracker.Current());
    }

    void SharedWtaTests::CurrentUnexpectedExitWithRetainedRefsRespawnsOnce()
    {
        details::UnexpectedExitRecoveryPolicy policy;
        policy.Arm(7);

        VERIFY_IS_TRUE(policy.ShouldRespawn(7, true, false, true));
        VERIFY_IS_FALSE(policy.ShouldRespawn(7, true, false, true));
    }

    void SharedWtaTests::UnexpectedExitWithoutRecoveryConditionsDoesNotRespawn()
    {
        details::UnexpectedExitRecoveryPolicy policy;
        policy.Arm(7);
        VERIFY_IS_FALSE(policy.ShouldRespawn(7, false, false, true));

        policy.Arm(8);
        VERIFY_IS_FALSE(policy.ShouldRespawn(8, true, true, true));

        policy.Arm(9);
        VERIFY_IS_FALSE(policy.ShouldRespawn(9, true, false, false));
    }

    void SharedWtaTests::DeliberateOrStaleExitDoesNotRespawn()
    {
        details::UnexpectedExitRecoveryPolicy policy;
        policy.Arm(7);

        VERIFY_IS_FALSE(policy.ShouldRespawn(6, true, false, true));
        VERIFY_IS_TRUE(policy.ShouldRespawn(7, true, false, true));

        policy.Arm(8);
        policy.Retire();
        VERIFY_IS_FALSE(policy.ShouldRespawn(8, true, false, true));
    }

    void SharedWtaTests::RecoveryReplacementExitDoesNotLoop()
    {
        details::UnexpectedExitRecoveryPolicy policy;
        policy.Arm(7);

        VERIFY_IS_TRUE(policy.ShouldRespawn(7, true, false, true));
        VERIFY_IS_FALSE(policy.ShouldRespawn(8, true, false, true));

        policy.Arm(9);
        VERIFY_IS_TRUE(policy.ShouldRespawn(9, true, false, true));
    }

    void SharedWtaTests::AllScopeRetirementJoinsSameRequest()
    {
        details::RetirementCoordinator coordinator;

        const auto first = coordinator.Register(true, "restart_agent_stack", "request-1");
        const auto second = coordinator.Register(true, "restart_agent_stack", "request-1");

        VERIFY_IS_FALSE(first.operationId.empty());
        VERIFY_IS_TRUE(first.shouldPublish);
        VERIFY_IS_FALSE(second.shouldPublish);
        VERIFY_ARE_EQUAL(first.operationId, second.operationId);

        VERIFY_IS_TRUE(coordinator.Complete(first.operationId));
        coordinator.ReleaseContinuation(first.operationId);
        const auto lateJoin = coordinator.Register(true, "restart_agent_stack", "request-1");
        VERIFY_ARE_EQUAL(first.operationId, lateJoin.operationId);
        VERIFY_IS_TRUE(lateJoin.alreadyCompleted);
        coordinator.ReleaseContinuation(lateJoin.operationId);
    }

    void SharedWtaTests::LiveSettingsObjectSharesGeneration()
    {
        details::LiveObjectGenerationTracker tracker;
        const auto settings = winrt::make<GenerationTestObject>(L"A");
        const auto sameSettings = settings;

        VERIFY_ARE_EQUAL(tracker.Get(settings), tracker.Get(sameSettings));
    }

    void SharedWtaTests::LaterSettingsObjectGetsNewGenerationAfterValueReuse()
    {
        details::LiveObjectGenerationTracker tracker;

        auto settings = winrt::make<GenerationTestObject>(L"A");
        const auto firstGeneration = tracker.Get(settings);
        settings = nullptr;

        auto replacement = winrt::make<GenerationTestObject>(L"B");
        const auto secondGeneration = tracker.Get(replacement);
        replacement = nullptr;

        const auto sameValueReplacement = winrt::make<GenerationTestObject>(L"A");
        const auto thirdGeneration = tracker.Get(sameValueReplacement);

        VERIFY_IS_LESS_THAN(firstGeneration, secondGeneration);
        VERIFY_IS_LESS_THAN(secondGeneration, thirdGeneration);
    }

    void SharedWtaTests::DistinctAllScopeRequestsRemainDistinct()
    {
        details::RetirementCoordinator coordinator;

        const auto first = coordinator.Register(true, "settings_master_configuration_changed", "settings-a");
        const auto second = coordinator.Register(true, "settings_master_configuration_changed", "settings-b");

        VERIFY_ARE_NOT_EQUAL(first.operationId, second.operationId);
        VERIFY_IS_TRUE(coordinator.ClaimAction(first.operationId, "restart_master"));
        VERIFY_IS_TRUE(coordinator.ClaimAction(second.operationId, "restart_master"));
    }

    void SharedWtaTests::TabScopeRetirementIsNeverDeduplicated()
    {
        details::RetirementCoordinator coordinator;

        const auto first = coordinator.Register(false, "agent_switch");
        const auto second = coordinator.Register(false, "agent_switch");

        VERIFY_IS_TRUE(first.shouldPublish);
        VERIFY_IS_TRUE(second.shouldPublish);
        VERIFY_ARE_NOT_EQUAL(first.operationId, second.operationId);
    }

    void SharedWtaTests::RetirementActionIsClaimedOnce()
    {
        details::RetirementCoordinator coordinator;
        const auto operation = coordinator.Register(true, "restart_agent_stack", "request-1");

        VERIFY_IS_TRUE(coordinator.ClaimAction(operation.operationId, "restart_master"));
        VERIFY_IS_FALSE(coordinator.ClaimAction(operation.operationId, "restart_master"));
    }

    void SharedWtaTests::TimedOutSettingsRetirementKeepsRestartClaimableAcrossPages()
    {
        details::RetirementCoordinator coordinator;
        const auto firstPage = coordinator.Register(
            true,
            "settings_master_configuration_changed",
            "settings-timeout");
        const auto secondPage = coordinator.Register(
            true,
            "settings_master_configuration_changed",
            "settings-timeout");

        VERIFY_ARE_EQUAL(firstPage.operationId, secondPage.operationId);
        VERIFY_IS_TRUE(coordinator.Complete(firstPage.operationId, true));
        coordinator.ReleaseContinuation(firstPage.operationId);

        VERIFY_IS_TRUE(coordinator.ClaimAction(secondPage.operationId, "restart_master"));
        VERIFY_IS_FALSE(coordinator.ClaimAction(firstPage.operationId, "restart_master"));
        coordinator.ReleaseContinuation(secondPage.operationId);

        VERIFY_IS_FALSE(coordinator.ClaimAction(firstPage.operationId, "restart_master"));
        VERIFY_IS_FALSE(coordinator.Complete(firstPage.operationId));
    }

    void SharedWtaTests::TimedOutRestartRetirementKeepsRestartClaimableAcrossPages()
    {
        details::RetirementCoordinator coordinator;
        const auto firstPage = coordinator.Register(true, "restart_agent_stack", "restart-timeout");
        const auto secondPage = coordinator.Register(true, "restart_agent_stack", "restart-timeout");

        VERIFY_ARE_EQUAL(firstPage.operationId, secondPage.operationId);
        VERIFY_IS_TRUE(coordinator.Complete(firstPage.operationId, true));
        VERIFY_IS_TRUE(coordinator.ClaimAction(firstPage.operationId, "restart_master"));
        coordinator.ReleaseContinuation(firstPage.operationId);

        VERIFY_IS_FALSE(coordinator.ClaimAction(secondPage.operationId, "restart_master"));
        coordinator.ReleaseContinuation(secondPage.operationId);

        const auto replacement = coordinator.Register(true, "restart_agent_stack", "restart-timeout");
        VERIFY_ARE_NOT_EQUAL(firstPage.operationId, replacement.operationId);
        VERIFY_IS_TRUE(replacement.shouldPublish);
    }

    void SharedWtaTests::CompletedRetirementHistoryIsBounded()
    {
        details::RetirementCoordinator coordinator;
        const auto inFlight = coordinator.Register(true, "restart_agent_stack", "in-flight");
        std::string firstCompletedId;
        std::string lastCompletedId;

        for (size_t i = 0; i <= details::RetirementCoordinator::CompletedHistoryLimit; ++i)
        {
            const auto requestId = "completed-" + std::to_string(i);
            const auto operation = coordinator.Register(true, "restart_agent_stack", requestId);
            if (i == 0)
            {
                firstCompletedId = operation.operationId;
            }
            lastCompletedId = operation.operationId;
            VERIFY_IS_TRUE(coordinator.Complete(operation.operationId));
            coordinator.ReleaseContinuation(operation.operationId);
        }

        const auto evicted = coordinator.Register(true, "restart_agent_stack", "completed-0");
        VERIFY_ARE_NOT_EQUAL(firstCompletedId, evicted.operationId);
        VERIFY_IS_TRUE(evicted.shouldPublish);

        const auto retained = coordinator.Register(
            true,
            "restart_agent_stack",
            "completed-" + std::to_string(details::RetirementCoordinator::CompletedHistoryLimit));
        VERIFY_ARE_EQUAL(lastCompletedId, retained.operationId);
        VERIFY_IS_TRUE(retained.alreadyCompleted);
        coordinator.ReleaseContinuation(retained.operationId);

        VERIFY_IS_TRUE(coordinator.ClaimAction(inFlight.operationId, "restart_master"));
        VERIFY_IS_TRUE(coordinator.Complete(inFlight.operationId));
        coordinator.ReleaseContinuation(inFlight.operationId);
    }

    void SharedWtaTests::ExpiredRetirementRequestCanRegisterAgain()
    {
        details::RetirementCoordinator coordinator;
        const auto first = coordinator.Register(true, "restart_agent_stack", "request-1");

        coordinator.Expire(first.operationId);
        const auto replacement = coordinator.Register(true, "restart_agent_stack", "request-1");

        VERIFY_ARE_NOT_EQUAL(first.operationId, replacement.operationId);
        VERIFY_IS_TRUE(replacement.shouldPublish);
    }

    void SharedWtaTests::CloseSupersedesPendingRebuild()
    {
        details::TabRetirementTracker tracker;

        VERIFY_IS_TRUE(tracker.BeginRecreation("tab-1"));
        VERIFY_IS_FALSE(tracker.RequestClose("tab-1"));
        VERIFY_IS_FALSE(tracker.Complete("tab-1"));
    }

    void SharedWtaTests::RestartSuppressionClearsBeforeReopen()
    {
        details::RestartSuppressionTracker tracker;

        tracker.Mark("tab-1");
        tracker.Clear("tab-1");
        VERIFY_IS_FALSE(tracker.Consume("tab-1"));

        tracker.Mark("tab-1");
        VERIFY_IS_TRUE(tracker.Consume("tab-1"));
        VERIFY_IS_FALSE(tracker.Consume("tab-1"));
    }

    void SharedWtaTests::RepeatedRestartRequestsAreCoalescedOnCompletion()
    {
        details::CoalescedRequest pending;

        pending.Queue("restart-1");
        pending.Queue("restart-2");
        VERIFY_IS_TRUE(pending.Pending());

        std::vector<std::string> restarted;
        if (const auto pendingRestart = pending.Take())
        {
            restarted.emplace_back(*pendingRestart);
        }

        VERIFY_ARE_EQUAL(static_cast<size_t>(1), restarted.size());
        VERIFY_ARE_EQUAL(std::string{ "restart-2" }, restarted.front());
        VERIFY_IS_FALSE(pending.Pending());
        VERIFY_IS_FALSE(pending.Take().has_value());
    }
}
