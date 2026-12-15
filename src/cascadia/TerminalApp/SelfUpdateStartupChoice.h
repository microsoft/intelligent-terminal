// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#pragma once

#include <optional>
#include <winrt/Microsoft.Terminal.Settings.Model.h>

namespace TerminalApp
{
    template<typename Save, typename CommitAndQuit>
    [[nodiscard]] bool CompleteUpdateStartupChoice(
        bool confirmed,
        winrt::Microsoft::Terminal::Settings::Model::FirstWindowPreference current,
        winrt::Microsoft::Terminal::Settings::Model::FirstWindowPreference selection,
        Save&& save,
        CommitAndQuit&& commitAndQuit)
    {
        using Preference = winrt::Microsoft::Terminal::Settings::Model::FirstWindowPreference;
        if (!confirmed)
        {
            return true;
        }

        std::optional<Preference> saved;
        if (current == Preference::DefaultProfile &&
            (selection == Preference::PersistedLayout || selection == Preference::PersistedLayoutAndContent))
        {
            if (!save(selection))
            {
                return false;
            }
            saved = selection;
        }
        commitAndQuit(saved);
        return true;
    }
}
