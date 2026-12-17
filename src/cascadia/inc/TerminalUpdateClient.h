// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.
#pragma once

#include <memory>
#include <optional>
#include <string>

namespace TerminalApp::SelfUpdate
{
    // Blocking calls, serialized by the owning process-wide UI session.
    // One workflow per client; recreate after cancellation or failure to retry.
    class Client
    {
    public:
        Client();
        ~Client();
        Client(const Client&) = delete;
        Client& operator=(const Client&) = delete;
        std::optional<std::wstring> Check();
        void Prepare();
        void Start();
        void Commit();
        void Cancel() noexcept;

        static void RefreshAutomatic();
        [[nodiscard]] static bool StartAutomatic(int show);

    private:
        struct Impl;
        std::unique_ptr<Impl> _impl;
    };
}
