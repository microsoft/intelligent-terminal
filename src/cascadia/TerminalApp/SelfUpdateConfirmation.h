// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#pragma once

#include "../WinRTUtils/inc/ScopedResourceLoader.h"
#include <utility>
#include <winrt/Microsoft.Terminal.Settings.Model.h>
#include <winrt/Windows.UI.Xaml.Automation.h>
#include <winrt/Windows.UI.Xaml.Controls.h>

namespace TerminalApp
{
    struct SelfUpdateConfirmation
    {
        using Preference = winrt::Microsoft::Terminal::Settings::Model::FirstWindowPreference;
        winrt::Windows::UI::Xaml::Controls::ContentDialog Dialog;
        winrt::Windows::UI::Xaml::Controls::ComboBox StartupChoice{ nullptr };

        explicit SelfUpdateConfirmation(Preference current)
        {
            using namespace winrt;
            using namespace winrt::Windows::UI::Xaml;
            using namespace winrt::Windows::UI::Xaml::Controls;
            const ScopedResourceLoader app{ L"TerminalApp/Resources" };
            Dialog.Title(box_value(app.GetLocalizedString(L"SelfUpdateConfirmTitle")));
            TextBlock warning;
            warning.Text(app.GetLocalizedString(L"SelfUpdateConfirmMessage"));
            warning.TextWrapping(TextWrapping::Wrap);
            Dialog.PrimaryButtonText(app.GetLocalizedString(L"AboutDialog_InstallUpdateButton/Content"));
            Dialog.CloseButtonText(app.GetLocalizedString(L"ConfirmCloseDialog_Cancel"));
            Dialog.DefaultButton(ContentDialogButton::Close);

            if (current == Preference::DefaultProfile)
            {
                const ScopedResourceLoader settings{ L"Microsoft.Terminal.Settings.Editor/Resources" };
                StackPanel content;
                content.Spacing(8);
                content.Children().Append(warning);
                StartupChoice = ComboBox{};
                const auto title = settings.GetLocalizedString(L"Globals_FirstWindowPreference/Header");
                StartupChoice.Header(box_value(title));
                StartupChoice.HorizontalAlignment(HorizontalAlignment::Stretch);
                Automation::AutomationProperties::SetName(StartupChoice, title);
                for (const auto& [mode, key] : {
                         std::pair{ Preference::DefaultProfile, L"Globals_FirstWindowPreferenceDefaultProfile/Content" },
                         std::pair{ Preference::PersistedLayout, L"Globals_FirstWindowPreferencePersistedLayout/Content" },
                         std::pair{ Preference::PersistedLayoutAndContent, L"Globals_FirstWindowPreferencePersistedLayoutAndContent/Content" },
                     })
                {
                    ComboBoxItem item;
                    TextBlock label;
                    label.Text(settings.GetLocalizedString(key));
                    label.TextWrapping(TextWrapping::Wrap);
                    Automation::AutomationProperties::SetName(item, label.Text());
                    item.Content(label);
                    item.Tag(box_value(mode));
                    StartupChoice.Items().Append(item);
                }
                StartupChoice.SelectedIndex(0);
                content.Children().Append(StartupChoice);
                TextBlock guidance;
                guidance.Text(app.GetLocalizedString(L"SelfUpdateRestoreLayoutReminder"));
                guidance.TextWrapping(TextWrapping::Wrap);
                content.Children().Append(guidance);
                Dialog.Content(content);
            }
            else
            {
                Dialog.Content(warning);
            }
        }

        Preference Selection() const
        {
            if (StartupChoice)
            {
                if (const auto item = StartupChoice.SelectedItem().try_as<winrt::Windows::UI::Xaml::Controls::ComboBoxItem>())
                {
                    return winrt::unbox_value<Preference>(item.Tag());
                }
            }
            return Preference::DefaultProfile;
        }
    };
}
