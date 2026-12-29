// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#pragma once

namespace TerminalApp::ShellIntegration
{
    [[nodiscard]] constexpr bool ShouldReconcile(const bool firstLoad, const bool hasExplicitDetection, const bool effectiveDetectionChanged) noexcept
    {
        return firstLoad ? hasExplicitDetection : effectiveDetectionChanged;
    }
}
