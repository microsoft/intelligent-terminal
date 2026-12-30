// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#include "pch.h"

#if defined(WT_BRANDING_RELEASE)
#include <windows.applicationmodel.background.h>
#include <winrt/Windows.ApplicationModel.h>
#include <winrt/Windows.Foundation.h>

using namespace Microsoft::WRL;

// The package update task runs in backgroundTaskHost. Only request the fixed
// packaged command here; do not wait for a provider or open a Terminal window.
class MarketplaceUpdateTask final :
    public RuntimeClass<RuntimeClassFlags<WinRt>, ABI::Windows::ApplicationModel::Background::IBackgroundTask>
{
    InspectableClass(L"Microsoft.IntelligentTerminal.MarketplaceUpdateTask", BaseTrust);

public:
    IFACEMETHODIMP Run(ABI::Windows::ApplicationModel::Background::IBackgroundTaskInstance*) noexcept override
    try
    {
        const auto launch = winrt::Windows::ApplicationModel::FullTrustProcessLauncher::LaunchFullTrustProcessForCurrentAppAsync(L"MarketplaceRefresh");
        if (launch.wait_for(std::chrono::seconds{ 5 }) == winrt::Windows::Foundation::AsyncStatus::Started)
        {
            launch.Cancel();
            return HRESULT_FROM_WIN32(ERROR_TIMEOUT);
        }
        launch.GetResults();
        return S_OK;
    }
    CATCH_RETURN()
};

ActivatableClass(MarketplaceUpdateTask);
#endif
