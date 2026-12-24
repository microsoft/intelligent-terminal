// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#pragma once

#include <Windows.h>
#include <bcrypt.h>
#include <array>
#include <charconv>
#include <chrono>
#include <filesystem>
#include <limits>
#include <map>
#include <optional>
#include <stdexcept>
#include <string>
#include <string_view>
#include <vector>

#pragma comment(lib, "bcrypt.lib")

namespace Microsoft::Terminal::ProgramResume
{
    // Provider-neutral Program Resume (OSC 7577) wire validation/decoding:
    // https://www.superlogical.com/rex/docs/build/program-resume
    // OSC 7501 is activity only: its task IDs/labels cannot identify a conversation.
    // Decoding an argv is not permission to execute it or bind a conversation.
    // Each enabled provider must separately admit an exact resume identity.
    struct Report
    {
        std::vector<std::wstring> argv;
        std::wstring cwd;
    };

    inline std::string Digest(const std::string_view text)
    {
        std::array<unsigned char, 32> bytes{};
        if (BCryptHash(BCRYPT_SHA256_ALG_HANDLE, nullptr, 0, reinterpret_cast<PUCHAR>(const_cast<char*>(text.data())), static_cast<ULONG>(text.size()), bytes.data(), static_cast<ULONG>(bytes.size())) < 0)
        {
            throw std::runtime_error("Unable to hash program resume report");
        }
        constexpr char hex[] = "0123456789abcdef";
        std::string result;
        for (const auto byte : bytes)
        {
            result += hex[byte >> 4];
            result += hex[byte & 15];
        }
        return result;
    }

    inline std::string NewToken()
    {
        std::array<unsigned char, 32> bytes{};
        if (BCryptGenRandom(nullptr, bytes.data(), static_cast<ULONG>(bytes.size()), BCRYPT_USE_SYSTEM_PREFERRED_RNG) < 0)
        {
            throw std::runtime_error("Unable to generate program resume token");
        }
        constexpr char hex[] = "0123456789abcdef";
        std::string result;
        for (const auto byte : bytes)
        {
            result += hex[byte >> 4];
            result += hex[byte & 15];
        }
        return result;
    }

    class Receiver
    {
    public:
        explicit Receiver(std::string token) : _token{ std::move(token) } {}

        // nullopt means ignored; an empty argv is an authenticated
        // withdrawal. The receiver owns validation state, never restore state.
        std::optional<Report> Receive(const std::string_view report, const int64_t now = std::chrono::duration_cast<std::chrono::seconds>(std::chrono::system_clock::now().time_since_epoch()).count())
        {
            constexpr std::string_view macKey = ":mac=";
            if (report.size() > 16384 || report.size() < macKey.size() + 64)
            {
                return std::nullopt;
            }
            const auto body = report.substr(0, report.size() - macKey.size() - 64);
            if (report.substr(body.size(), macKey.size()) != macKey)
            {
                return std::nullopt;
            }
            const auto expected = Digest(std::string{ body } + ":" + _token);
            unsigned int difference = 0;
            for (size_t i = 0; i < expected.size(); ++i)
            {
                difference |= static_cast<unsigned char>(expected[i] ^ report[body.size() + macKey.size() + i]);
            }
            if (difference)
            {
                return std::nullopt;
            }

            std::map<std::string_view, std::string_view> fields;
            bool valid = true;
            for (const auto pair : _split(body, ':'))
            {
                const auto equals = pair.find('=');
                const auto key = pair.substr(0, equals);
                if (equals == std::string_view::npos || key.empty() ||
                    key.find_first_not_of("abcdefghijklmnopqrstuvwxyz") != std::string_view::npos)
                {
                    valid = false;
                    continue;
                }
                const auto value = pair.substr(equals + 1);
                valid &= fields.emplace(key, value).second;
                valid &= value.find_first_not_of("ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789_.,+/=-") == std::string_view::npos;
            }
            const auto time = _number(fields["time"]);
            const auto pid = _number(fields["pid"]);
            if (!time || *time > now + 60 || *time < now - 60 || !pid || *pid > (std::numeric_limits<DWORD>::max)())
            {
                return std::nullopt;
            }
            // A managed launch has one foreground CLI owner. Do not let another
            // process replace/clear its record, or an older report replay it.
            if ((_pid && *_pid != *pid) || *time < _lastTime)
            {
                return std::nullopt;
            }
            _pid = *pid;
            _lastTime = *time;
            if (!valid || fields.contains("mac"))
            {
                return Report{};
            }
            if (const auto need = fields.find("need"); need != fields.end())
            {
                for (const auto key : _split(need->second, ','))
                {
                    if (key != "pid" && key != "time" && key != "mac" && key != "argv" && key != "cwd" && key != "clear" && key != "need")
                    {
                        return Report{};
                    }
                }
            }
            if (fields.contains("clear") || !fields.contains("argv"))
            {
                return Report{};
            }
            Report decodedReport;
            for (const auto encoded : _split(fields["argv"], ','))
            {
                const auto decoded = _decode(encoded);
                if (!decoded)
                {
                    return Report{};
                }
                decodedReport.argv.push_back(*decoded);
            }
            if (decodedReport.argv.empty())
            {
                return Report{};
            }
            if (const auto cwd = fields.find("cwd"); cwd != fields.end())
            {
                const auto decoded = _decode(cwd->second);
                if (!decoded || !std::filesystem::path{ *decoded }.is_absolute())
                {
                    return Report{};
                }
                decodedReport.cwd = *decoded;
            }
            return decodedReport;
        }

    private:
        std::string _token;
        std::optional<int64_t> _pid;
        int64_t _lastTime{ 0 };

        static std::vector<std::string_view> _split(std::string_view text, const char separator)
        {
            std::vector<std::string_view> result;
            for (;;)
            {
                const auto end = text.find(separator);
                result.push_back(text.substr(0, end));
                if (end == std::string_view::npos)
                {
                    return result;
                }
                text.remove_prefix(end + 1);
            }
        }

        static std::optional<int64_t> _number(const std::string_view text)
        {
            if (text.empty())
            {
                return std::nullopt;
            }
            int64_t value{};
            const auto parsed = std::from_chars(text.data(), text.data() + text.size(), value);
            return !text.empty() && text.front() >= '1' && text.front() <= '9' &&
                           parsed.ec == std::errc{} && parsed.ptr == text.data() + text.size() ?
                       std::optional{ value } :
                       std::nullopt;
        }

        static std::optional<std::wstring> _decode(std::string_view encoded)
        {
            constexpr std::string_view alphabet = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
            const auto padding = encoded.find('=');
            if (padding != std::string_view::npos)
            {
                const auto count = encoded.size() - padding;
                if (count > 2 || encoded.size() % 4 != 0 || encoded.substr(padding).find_first_not_of('=') != std::string_view::npos)
                {
                    return std::nullopt;
                }
                encoded = encoded.substr(0, padding);
            }
            if (encoded.size() % 4 == 1)
            {
                return std::nullopt;
            }
            std::string bytes;
            unsigned int bits = 0;
            unsigned int available = 0;
            for (const auto c : encoded)
            {
                const auto value = alphabet.find(c);
                if (value == std::string_view::npos)
                {
                    return std::nullopt;
                }
                bits = (bits << 6) | static_cast<unsigned int>(value);
                available += 6;
                if (available >= 8)
                {
                    available -= 8;
                    bytes += static_cast<char>((bits >> available) & 255);
                }
            }
            if (available && (bits & ((1u << available) - 1)))
            {
                return std::nullopt;
            }
            if (bytes.empty())
            {
                return std::wstring{};
            }
            const auto count = MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS, bytes.data(), static_cast<int>(bytes.size()), nullptr, 0);
            if (!count)
            {
                return std::nullopt;
            }
            std::wstring text(count, L'\0');
            MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS, bytes.data(), static_cast<int>(bytes.size()), text.data(), count);
            for (const auto c : text)
            {
                if (c < 0x20 || (c >= 0x7f && c <= 0x9f))
                {
                    return std::nullopt;
                }
            }
            return text;
        }
    };
}

namespace Microsoft::Terminal::CopilotResume
{
    using ProgramResume::Digest;
    using ProgramResume::NewToken;

    struct Identity
    {
        std::wstring sessionId;
        std::wstring cwd;
    };

    inline bool IsSessionId(const std::wstring_view text) noexcept
    {
        if (text.size() != 36)
        {
            return false;
        }
        for (size_t i = 0; i < text.size(); ++i)
        {
            if (i == 8 || i == 13 || i == 18 || i == 23)
            {
                if (text[i] != L'-')
                {
                    return false;
                }
            }
            else if (!((text[i] >= L'0' && text[i] <= L'9') ||
                       (text[i] >= L'a' && text[i] <= L'f') || (text[i] >= L'A' && text[i] <= L'F')))
            {
                return false;
            }
        }
        return true;
    }

    // Only Copilot is enabled/proven. Future providers need their own admission
    // rule and managed resume builder; never execute the reported argv.
    inline Identity Admit(const ProgramResume::Report& report)
    {
        const auto& argv = report.argv;
        if (argv.empty())
        {
            return {};
        }
        const std::filesystem::path executable{ argv.front() };
        const auto name = executable.filename().wstring();
        if ((name != L"copilot" && name != L"copilot.exe" && name != L"copilot.cmd") ||
            (executable.has_parent_path() && !executable.is_absolute()))
        {
            return {};
        }
        Identity identity;
        for (size_t i = 1; i < argv.size(); ++i)
        {
            std::wstring_view id;
            if (argv[i].starts_with(L"--resume="))
            {
                id = std::wstring_view{ argv[i] }.substr(9);
            }
            else if (argv[i] == L"--resume" && i + 1 < argv.size())
            {
                id = argv[++i];
            }
            else
            {
                continue;
            }
            if (!identity.sessionId.empty() || !IsSessionId(id))
            {
                return {};
            }
            identity.sessionId = id;
        }
        if (!identity.sessionId.empty())
        {
            identity.cwd = report.cwd;
        }
        return identity;
    }

    class Receiver
    {
    public:
        explicit Receiver(std::string token) : _wire{ std::move(token) } {}

        std::optional<Identity> Receive(const std::string_view report, const int64_t now = std::chrono::duration_cast<std::chrono::seconds>(std::chrono::system_clock::now().time_since_epoch()).count())
        {
            if (const auto decoded = _wire.Receive(report, now))
            {
                return Admit(*decoded);
            }
            return std::nullopt;
        }

    private:
        ProgramResume::Receiver _wire;
    };
}
