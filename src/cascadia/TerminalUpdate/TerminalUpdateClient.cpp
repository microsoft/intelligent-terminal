// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <winrt/base.h>
#include <filesystem>
#include <vector>
#include "../inc/TerminalUpdateClient.h"
#include "../../../installer/updater/include/terminal_update.h"

namespace TerminalApp::SelfUpdate
{
    struct Client::Impl
    {
        HMODULE module{};
        void* context{};
        decltype(&itu_destroy) destroy{};
        decltype(&itu_check) check{};
        decltype(&itu_version) version{};
        decltype(&itu_prepare) prepare{};
        decltype(&itu_start) start{};
        decltype(&itu_commit) commit{};
        decltype(&itu_cancel) cancel{};

        ~Impl()
        {
            if (context && destroy)
            {
                destroy(context);
            }
            if (module)
            {
                FreeLibrary(module);
            }
        }

        template<typename T>
        T Bind(const char* name)
        {
            const auto result = GetProcAddress(module, name);
            if (!result)
            {
                winrt::throw_last_error();
            }
            return reinterpret_cast<T>(result);
        }

        static void CheckResult(const int32_t result)
        {
            if (result != ITU_OK)
            {
                winrt::throw_hresult(E_FAIL);
            }
        }
    };

    Client::Client() :
        _impl{ std::make_unique<Impl>() }
    {
        std::vector<wchar_t> path(32768);
        const auto length = GetModuleFileNameW(nullptr, path.data(), static_cast<DWORD>(path.size()));
        if (!length || length >= path.size())
        {
            winrt::throw_last_error();
        }
        const auto library = std::filesystem::path{ path.data() }.parent_path() / L"terminal_update.dll";
        _impl->module = LoadLibraryExW(library.c_str(), nullptr, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32);
        if (!_impl->module)
        {
            winrt::throw_last_error();
        }
        const auto abi = _impl->Bind<decltype(&itu_abi_version)>("itu_abi_version");
        if (abi() != ITU_ABI_VERSION)
        {
            winrt::throw_hresult(E_NOINTERFACE);
        }
        _impl->destroy = _impl->Bind<decltype(&itu_destroy)>("itu_destroy");
        _impl->check = _impl->Bind<decltype(&itu_check)>("itu_check");
        _impl->version = _impl->Bind<decltype(&itu_version)>("itu_version");
        _impl->prepare = _impl->Bind<decltype(&itu_prepare)>("itu_prepare");
        _impl->start = _impl->Bind<decltype(&itu_start)>("itu_start");
        _impl->commit = _impl->Bind<decltype(&itu_commit)>("itu_commit");
        _impl->cancel = _impl->Bind<decltype(&itu_cancel)>("itu_cancel");
        Impl::CheckResult(_impl->Bind<decltype(&itu_create)>("itu_create")(ITU_ABI_VERSION, &_impl->context));
    }

    Client::~Client() = default;

    std::optional<std::wstring> Client::Check()
    {
        const auto result = _impl->check(_impl->context);
        if (result == ITU_NO_UPDATE)
        {
            return std::nullopt;
        }
        Impl::CheckResult(result);
        size_t length{};
        if (_impl->version(_impl->context, nullptr, 0, &length) != ITU_BUFFER_TOO_SMALL || !length || length > 128)
        {
            winrt::throw_hresult(E_UNEXPECTED);
        }
        std::vector<char> text(length);
        Impl::CheckResult(_impl->version(_impl->context, text.data(), text.size(), &length));
        return std::wstring{ winrt::to_hstring(text.data()) };
    }

    void Client::Prepare() { Impl::CheckResult(_impl->prepare(_impl->context)); }
    void Client::Start() { Impl::CheckResult(_impl->start(_impl->context)); }
    void Client::Commit() { Impl::CheckResult(_impl->commit(_impl->context)); }
    void Client::Cancel() noexcept { _impl->cancel(_impl->context); }
}
