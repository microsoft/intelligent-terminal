// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#pragma once

#include <cstdint>
#include <filesystem>
#include <optional>
#include <string>
#include <string_view>

namespace winrt::Microsoft::Terminal::Settings::Model::implementation
{
    std::optional<std::string> ComposeAutomaticUpdateReset(std::string_view defaults, std::string_view previous);

    inline bool MatchesNewPackageData(const uint64_t installed, const uint64_t packageData, const uint64_t localState) noexcept
    {
        // Windows reports last update too. The timestamp is corroboration,
        // not permission to enroll when any earlier data survives.
        constexpr uint64_t provisioningWindow = 5 * 10'000'000; // FILETIME ticks
        return installed != 0 && packageData >= installed &&
               packageData - installed <= provisioningWindow && localState == packageData;
    }

    inline bool IsPristineUpdateDirectory(const std::filesystem::path& path, const bool allowMissing, const bool afterStateLock = false)
    {
        const auto attributes = GetFileAttributesW(path.c_str());
        if (attributes == INVALID_FILE_ATTRIBUTES)
        {
            const auto error = GetLastError();
            return allowMissing && (error == ERROR_FILE_NOT_FOUND || error == ERROR_PATH_NOT_FOUND);
        }
        if (!(attributes & FILE_ATTRIBUTE_DIRECTORY) || (attributes & FILE_ATTRIBUTE_REPARSE_POINT))
        {
            return false;
        }

        std::error_code error;
        std::filesystem::directory_iterator current{ path, error };
        bool foundStateLock = false;
        for (; !error && current != std::filesystem::directory_iterator{}; current.increment(error))
        {
            if (!afterStateLock || current->path().filename() != L"state.json.sidebar.lock" ||
                !std::filesystem::is_regular_file(current->symlink_status(error)))
            {
                return false;
            }
            foundStateLock = true;
        }
        return !error && foundStateLock == afterStateLock;
    }

    inline bool HasPristineUpdateSettings(const std::filesystem::path& localState,
                                          const std::filesystem::path& legacyState,
                                          const std::filesystem::path& unpackagedState,
                                          const std::filesystem::path& productCache,
                                          const bool afterStateLock = false)
    {
        return IsPristineUpdateDirectory(localState, false, afterStateLock) &&
               IsPristineUpdateDirectory(legacyState, true) &&
               IsPristineUpdateDirectory(unpackagedState, true) &&
               IsPristineUpdateDirectory(productCache, true);
    }

    inline bool PublishInitialUpdateSettings(const std::filesystem::path& temporary, const std::filesystem::path& settings) noexcept
    {
        return MoveFileExW(temporary.c_str(), settings.c_str(), MOVEFILE_WRITE_THROUGH) != FALSE;
    }
}
