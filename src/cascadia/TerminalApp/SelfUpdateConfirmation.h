// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#pragma once

#include "../WinRTUtils/inc/ScopedResourceLoader.h"
#include <limits>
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
                content.Spacing(16);
                content.Children().Append(warning);
                Grid choice;
                choice.ColumnSpacing(12);
                ColumnDefinition labelColumn;
                labelColumn.Width(GridLength{ 1, GridUnitType::Auto });
                choice.ColumnDefinitions().Append(labelColumn);
                choice.ColumnDefinitions().Append(ColumnDefinition{});
                choice.RowDefinitions().Append(RowDefinition{});
                choice.RowDefinitions().Append(RowDefinition{});
                for (const auto& row : choice.RowDefinitions())
                {
                    row.Height(GridLength{ 1, GridUnitType::Auto });
                }

                TextBlock label;
                label.Text(app.GetLocalizedString(L"SelfUpdateRestoreLayoutReminder"));
                label.TextWrapping(TextWrapping::Wrap);
                StackPanel caption;
                caption.Spacing(4);
                caption.VerticalAlignment(VerticalAlignment::Center);
                caption.Children().Append(label);
                TextBlock hint;
                hint.Text(app.GetLocalizedString(L"SelfUpdateStartupPersistenceHint"));
                hint.TextWrapping(TextWrapping::Wrap);
                caption.Children().Append(hint);
                choice.Children().Append(caption);
                StartupChoice = ComboBox{};
                StartupChoice.HorizontalAlignment(HorizontalAlignment::Left);
                StartupChoice.VerticalAlignment(VerticalAlignment::Center);
                StartupChoice.MaxWidth(340);
                Automation::AutomationProperties::SetLabeledBy(StartupChoice, label);
                Automation::AutomationProperties::SetName(StartupChoice, label.Text());
                const auto help = app.GetLocalizedString(L"SelfUpdateStartupChoiceHelp");
                Automation::AutomationProperties::SetHelpText(StartupChoice, help);
                ToolTipService::SetToolTip(StartupChoice, box_value(help));
                for (const auto& [mode, key] : {
                         std::pair{ Preference::DefaultProfile, L"Globals_FirstWindowPreferenceDefaultProfile/Content" },
                         std::pair{ Preference::PersistedLayout, L"Globals_FirstWindowPreferencePersistedLayout/Content" },
                         std::pair{ Preference::PersistedLayoutAndContent, L"Globals_FirstWindowPreferencePersistedLayoutAndContent/Content" },
                     })
                {
                    ComboBoxItem item;
                    TextBlock text;
                    text.Text(settings.GetLocalizedString(key));
                    text.TextWrapping(TextWrapping::Wrap);
                    Automation::AutomationProperties::SetName(item, text.Text());
                    item.Content(text);
                    item.Tag(box_value(mode));
                    StartupChoice.Items().Append(item);
                }
                StartupChoice.SelectedIndex(2);
                const auto arrange = [weakCaption = make_weak(caption), weakChoice = make_weak(StartupChoice)](const Grid& grid, const double width) {
                    if (const auto caption = weakCaption.get(); caption)
                    {
                        if (const auto input = weakChoice.get())
                        {
                            caption.Measure({ static_cast<float>(width), std::numeric_limits<float>::infinity() });
                            const auto stack = width < caption.DesiredSize().Width + 252;
                            Grid::SetColumn(input, stack ? 0 : 1);
                            Grid::SetRow(input, stack ? 1 : 0);
                            Grid::SetColumnSpan(caption, stack ? 2 : 1);
                            Grid::SetColumnSpan(input, stack ? 2 : 1);
                            grid.RowSpacing(stack ? 6 : 0);
                        }
                    }
                };
                choice.Children().Append(StartupChoice);
                arrange(choice, 0);
                choice.SizeChanged([arrange](const winrt::Windows::Foundation::IInspectable& sender, const SizeChangedEventArgs& args) {
                    arrange(sender.as<Grid>(), args.NewSize().Width);
                });
                content.Children().Append(choice);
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
