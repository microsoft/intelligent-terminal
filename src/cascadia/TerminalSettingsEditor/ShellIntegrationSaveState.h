// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#pragma once

#include <utility>

namespace Microsoft::Terminal::Settings::Editor
{
    // Keep successful-save history independent of the file-watcher reload.
    class ShellIntegrationSaveState
    {
    public:
        explicit ShellIntegrationSaveState(const bool enabled) noexcept :
            _enabled{ enabled }
        {
        }

        void SettingsReloaded(const bool enabled) noexcept
        {
            _enabled = enabled;
        }

        bool ObserveSave(const bool enabled, const bool saved) noexcept
        {
            return saved && !std::exchange(_enabled, enabled) && enabled;
        }

    private:
        bool _enabled;
    };
}
