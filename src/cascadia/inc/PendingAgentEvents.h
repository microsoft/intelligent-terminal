// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#pragma once

#include <algorithm>
#include <chrono>
#include <memory>
#include <deque>
#include <string>
#include <json/json.h>

namespace Microsoft::Terminal::Protocol
{
    // Only bridges the gap between the first hook and the master listener's
    // subscription. The COM fan-out lock serializes Push with Drain. Never
    // retain terminal output, commands, or arbitrary session/control requests.
    class PendingAgentEvents
    {
    public:
        using Clock = std::chrono::steady_clock;
        static constexpr size_t MaxEvents = 64;
        static constexpr size_t MaxBytes = 512 * 1024;
        static constexpr auto Lifetime = std::chrono::seconds{ 15 };

        void Push(const std::string& json, const Clock::time_point now)
        {
            _Expire(now);
            // No JSON parsing on the normal shell path. Terminal and the COM
            // bridge both use compact JsonCpp serialization for these events.
            if (json.size() > MaxBytes ||
                (json.find("\"method\":\"agent_event\"") == std::string::npos &&
                 (_events.empty() || (json.find("\"method\":\"connection_state\"") == std::string::npos &&
                                     json.find("\"sequence\":\"osc:133;A\"") == std::string::npos))))
            {
                return;
            }
            Json::Value event;
            const std::unique_ptr<Json::CharReader> reader{ Json::CharReaderBuilder{}.newCharReader() };
            if (!reader->parse(json.data(), json.data() + json.size(), &event, nullptr) || !event.isObject() || !event["params"].isObject())
            {
                return;
            }
            const auto& params = event["params"];
            if (!params["pane_id"].isString())
            {
                return;
            }
            const auto pane = params["pane_id"].asString();
            if (pane.empty())
            {
                return;
            }
            const bool hook = event["method"] == "agent_event" && params["event"].isString() && params["event"].asString().starts_with("agent.");
            if (!hook)
            {
                // A very short-lived CLI may return to the prompt or exit
                // before Subscribe. Deliver its retirement in the same order.
                const bool retired = (event["method"] == "vt_sequence" && params["sequence"] == "osc:133;A") ||
                                     (event["method"] == "connection_state" && (params["state"] == "closed" || params["state"] == "failed"));
                if (!retired || std::ranges::none_of(_events, [&](const auto& entry) { return entry.pane == pane; }))
                {
                    return;
                }
            }
            while (_events.size() >= MaxEvents || _bytes + json.size() > MaxBytes)
            {
                _Pop();
            }
            _events.push_back({ now, pane, json });
            _bytes += json.size();
        }

        template<typename Deliver>
        void Drain(const Clock::time_point now, Deliver&& deliver)
        {
            _Expire(now);
            while (!_events.empty())
            {
                deliver(_events.front().json);
                _Pop();
            }
        }

    private:
        struct Entry
        {
            Clock::time_point time;
            std::string pane;
            std::string json;
        };
        std::deque<Entry> _events;
        size_t _bytes{};

        void _Pop() noexcept
        {
            _bytes -= _events.front().json.size();
            _events.pop_front();
        }

        void _Expire(const Clock::time_point now) noexcept
        {
            while (!_events.empty() && now - _events.front().time >= Lifetime)
            {
                _Pop();
            }
        }
    };
}
