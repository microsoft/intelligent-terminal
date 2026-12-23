// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#include "precomp.h"
#include "../TerminalApp/ShellIntegrationReconcile.h"
#include "../TerminalSettingsEditor/ShellIntegrationSaveState.h"

using namespace WEX::TestExecution;
using Microsoft::Terminal::Settings::Editor::ShellIntegrationSaveState;

namespace TerminalAppUnitTests
{
    class ShellIntegrationSaveTests
    {
        TEST_CLASS(ShellIntegrationSaveTests);
        TEST_METHOD(SuccessfulEnableRequestsOnce);
        TEST_METHOD(FailedWritesPreserveBaselineForRetry);
        TEST_METHOD(ExternalReloadRefreshesBaseline);
        TEST_METHOD(InitialLoadPreservesExplicitSettingGate);
        TEST_METHOD(ReloadOnlyReconcilesEffectiveDetectionChanges);
    };

    void ShellIntegrationSaveTests::SuccessfulEnableRequestsOnce()
    {
        ShellIntegrationSaveState state{ true };
        // Default/unchanged detection, unrelated edits and detect-to-suggest
        // all retain the same effective detection value.
        VERIFY_IS_FALSE(state.ObserveSave(true, true));
        VERIFY_IS_FALSE(state.ObserveSave(true, true));
        VERIFY_IS_FALSE(state.ObserveSave(false, true));
        VERIFY_IS_FALSE(state.ObserveSave(false, true));

        uint32_t requests = 0;
        if (state.ObserveSave(true, true))
        {
            ++requests;
            // The request handler can reenter Save before a settings reload.
            if (state.ObserveSave(true, true))
            {
                ++requests;
            }
        }
        VERIFY_ARE_EQUAL(1u, requests);
        VERIFY_IS_FALSE(state.ObserveSave(true, true));
        VERIFY_IS_FALSE(state.ObserveSave(false, true));
        VERIFY_IS_TRUE(state.ObserveSave(true, true));
    }

    void ShellIntegrationSaveTests::FailedWritesPreserveBaselineForRetry()
    {
        ShellIntegrationSaveState state{ false };
        VERIFY_IS_FALSE(state.ObserveSave(true, false));
        VERIFY_IS_FALSE(state.ObserveSave(true, false));
        VERIFY_IS_TRUE(state.ObserveSave(true, true));
        VERIFY_IS_FALSE(state.ObserveSave(true, true));

        // A failed disabling write must not manufacture another enable edge.
        VERIFY_IS_FALSE(state.ObserveSave(false, false));
        VERIFY_IS_FALSE(state.ObserveSave(true, true));
        VERIFY_IS_FALSE(state.ObserveSave(false, true));
        VERIFY_IS_TRUE(state.ObserveSave(true, true));
    }

    void ShellIntegrationSaveTests::ExternalReloadRefreshesBaseline()
    {
        ShellIntegrationSaveState state{ false };
        VERIFY_IS_FALSE(state.ObserveSave(false, true));
        VERIFY_IS_TRUE(state.ObserveSave(true, true));
        // Resetting unsaved edits from the stale source is not an external
        // reload: keep the successful-save baseline until settings are loaded.
        VERIFY_IS_FALSE(state.ObserveSave(true, true));

        state.SettingsReloaded(false);
        VERIFY_IS_TRUE(state.ObserveSave(true, true));
        state.SettingsReloaded(false);
        state.SettingsReloaded(true);
        VERIFY_IS_FALSE(state.ObserveSave(true, true));
        state.SettingsReloaded(false);
        VERIFY_IS_FALSE(state.ObserveSave(true, false));
        VERIFY_IS_TRUE(state.ObserveSave(true, true));
    }

    void ShellIntegrationSaveTests::InitialLoadPreservesExplicitSettingGate()
    {
        using TerminalApp::ShellIntegration::ShouldReconcile;
        // Startup still reconciles an explicit ON or OFF preference, but
        // not an implicit default, regardless of the initial snapshot value.
        for (const bool changed : { false, true })
        {
            VERIFY_IS_FALSE(ShouldReconcile(true, false, changed));
            VERIFY_IS_TRUE(ShouldReconcile(true, true, changed));
        }
    }

    void ShellIntegrationSaveTests::ReloadOnlyReconcilesEffectiveDetectionChanges()
    {
        using TerminalApp::ShellIntegration::ShouldReconcile;
        ShellIntegrationSaveState state{ true };
        // OFF->ON before one Save can make default ON explicit without a
        // net change. Neither Save nor its reload may request installation.
        VERIFY_IS_FALSE(state.ObserveSave(true, true));
        VERIFY_IS_FALSE(ShouldReconcile(false, true, false));

        for (const bool hasExplicit : { false, true })
        {
            VERIFY_IS_FALSE(ShouldReconcile(false, hasExplicit, false));
            // Actual ON/OFF changes still reconcile, including sync arrivals
            // and removing an explicit value to return to a different default.
            VERIFY_IS_TRUE(ShouldReconcile(false, hasExplicit, true));
            VERIFY_IS_FALSE(ShouldReconcile(false, hasExplicit, false));
        }
    }
}
