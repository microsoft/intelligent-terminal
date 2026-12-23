// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

// AgentPolicy.h — Centralized GPO (Group Policy) reader for AI agent settings.
//
// Reads registry values under Software\Policies\Microsoft\IntelligentTerminal
// (HKLM first, then HKCU) and caches the results. All consumers query this
// module instead of reading the registry directly.
//
// Header-only: each consuming DLL gets its own inline-static cache. This avoids
// cross-DLL export issues while ensuring each module has a consistent view of
// the registry state after Reload().
//
// Policy values:
//   AllowedAgents      REG_MULTI_SZ  Allowlist of agent IDs. Absent = all allowed.
//   AllowCustomAgents  REG_DWORD     0 = blocked, 1 = allowed. Absent = allowed.
//   AllowAutoFix       REG_DWORD     0 = blocked, 1 = allowed. Absent = allowed.
//   AllowAgentSessionHooks REG_DWORD  0 = blocked, 1 = allowed. Absent = allowed.
//   AllowAutomaticApproval REG_DWORD 0 = blocked, 1 = allowed. Absent = allowed.
//                                    Gates the global agentPane.yoloMode setting
//                                    and provider-native Yolo config changes.

#pragma once

#include <atomic>
#include <memory>
#include <set>
#include <optional>
#include <string>
#include <string_view>
#include <mutex>
#include <utility>
#include <vector>
#include <wil/registry.h>

namespace Microsoft::Terminal::Settings::Model::AgentPolicy
{
    // Case-insensitive comparison for agent IDs (e.g. "Copilot" should match "copilot").
    // Uses CompareStringOrdinal to avoid per-comparison heap allocations.
    struct CaseInsensitiveLess
    {
        using is_transparent = void;
        bool operator()(std::wstring_view a, std::wstring_view b) const
        {
            return CompareStringOrdinal(
                       a.data(), static_cast<int>(a.size()),
                       b.data(), static_cast<int>(b.size()),
                       TRUE) == CSTR_LESS_THAN;
        }
    };

    // Whether a particular feature is allowed, blocked, or unset by policy.
    enum class PolicyState
    {
        NotConfigured, // IT admin has not set this policy — feature is allowed by default
        Allowed,       // Explicitly allowed
        Blocked        // Explicitly blocked
    };

    // Snapshot of all agent-related GPO values.
    struct PolicySnapshot
    {
        // nullopt = AllowedAgents not configured (all allowed).
        // empty set = configured but empty (none allowed).
        std::optional<std::set<std::wstring, CaseInsensitiveLess>> allowedAgents;

        PolicyState customAgents{ PolicyState::NotConfigured };
        PolicyState autoFix{ PolicyState::NotConfigured };
        PolicyState agentSessionHooks{ PolicyState::NotConfigured };
        PolicyState yoloMode{ PolicyState::NotConfigured };
        uint32_t sources{};
    };

    // ── Private implementation details ──────────────────────────────────

    inline constexpr wchar_t PolicyRegKey[] = LR"(Software\Policies\Microsoft\IntelligentTerminal)";
    inline constexpr std::wstring_view PolicyWatchRegKey{ PolicyRegKey };

    enum class WatchBinding
    {
        Unknown,
        Ancestor,
        Direct
    };

    struct PolicyWatcher
    {
        wil::unique_registry_watcher_nothrow handle;
        WatchBinding binding{ WatchBinding::Unknown };
    };

    inline uint32_t HiveBit(HKEY root) noexcept
    {
        return root == HKEY_LOCAL_MACHINE ? 1u : 2u;
    }

    // Remember reads even if another refresh overwrites the snapshot before the
    // dispatcher sees a short-lived product key's creation and deletion.
    struct PolicyObservations
    {
        uint32_t observed{};

        void Record(uint32_t sources) noexcept
        {
            observed |= sources;
        }

        uint32_t Take(uint32_t retained = 0) noexcept
        {
            return std::exchange(observed, retained);
        }

        bool ConsumeChange(WatchBinding previous, WatchBinding current, HKEY root) noexcept
        {
            if (current != WatchBinding::Ancestor)
            {
                return true;
            }

            // This hive is now absent. Handle its deletion once, even if the
            // settings file is invalid. A subsequent policy read sets the bit again.
            const auto bit = HiveBit(root);
            const bool wasObserved = (observed & bit) != 0;
            observed &= ~bit;
            return previous != WatchBinding::Ancestor || wasObserved;
        }
    };

    namespace details
    {
        inline wil::unique_registry_watcher_nothrow CreatePolicyChangeWatcher(
            wil::unique_hkey&& key,
            const bool recursive,
            wistd::function<void(wil::RegistryChangeKind)>&& callback) noexcept
        {
            return wil::make_registry_watcher_nothrow(
                std::move(key),
                recursive,
                std::move(callback));
        }

        inline wil::unique_registry_watcher_nothrow CreatePolicyChangeWatcher(
            wil::unique_hkey&& key,
            wistd::function<void(wil::RegistryChangeKind)>&& callback) noexcept
        {
            return CreatePolicyChangeWatcher(std::move(key), true, std::move(callback));
        }

        template<typename Callback>
        PolicyWatcher WatchPolicyPath(
            HKEY root,
            const std::wstring_view targetPath,
            const Callback& callback)
        {
            std::wstring candidate{ targetPath };
            bool confirmedMissing = true;
            unsigned retries = 0;
            for (;;)
            {
                wil::unique_hkey key;
                const auto result = RegOpenKeyExW(root, candidate.c_str(), 0, KEY_NOTIFY, &key);
                if (result == ERROR_SUCCESS)
                {
                    const bool direct = candidate.size() == targetPath.size();
                    auto watcher = CreatePolicyChangeWatcher(std::move(key), direct, Callback{ callback });
                    if (!watcher || !confirmedMissing)
                    {
                        return { std::move(watcher), WatchBinding::Unknown };
                    }
                    if (direct)
                    {
                        return { std::move(watcher), WatchBinding::Direct };
                    }

                    // Close the probe/arm gap: a nonrecursive watch only sees the
                    // next path component, not later writes beneath a newly created child.
                    const auto start = candidate.empty() ? 0 : candidate.size() + 1;
                    const std::wstring next{ targetPath.substr(0, targetPath.find(L'\\', start)) };
                    wil::unique_hkey child;
                    const auto probe = RegOpenKeyExW(root, next.c_str(), 0, KEY_NOTIFY, &child);
                    if (probe == ERROR_FILE_NOT_FOUND || probe == ERROR_PATH_NOT_FOUND)
                    {
                        return { std::move(watcher), WatchBinding::Ancestor };
                    }
                    if (probe != ERROR_SUCCESS || ++retries > 4)
                    {
                        return { std::move(watcher), WatchBinding::Unknown };
                    }
                    candidate.assign(targetPath);
                    continue;
                }
                confirmedMissing = confirmedMissing && (result == ERROR_FILE_NOT_FOUND || result == ERROR_PATH_NOT_FOUND);
                if (candidate.empty())
                {
                    return {};
                }

                const auto separator = candidate.find_last_of(L'\\');
                if (separator == std::wstring::npos)
                {
                    candidate.clear();
                }
                else
                {
                    candidate.resize(separator);
                }
            }
        }
    }

    // Per-DLL cached snapshot, protected by a mutex.
    // Reload() builds a new snapshot and swaps it under the lock.
    // _GetSnapshot() reads the shared_ptr under the same lock.
    inline std::mutex s_policyMutex;
    inline std::shared_ptr<const PolicySnapshot> s_snapshot;
    inline PolicyObservations s_observations;
    inline std::atomic_bool s_loaded{ false }; // true once Reload() has run in this DLL

    inline uint32_t TakeObservedPolicyHives(bool retainSnapshot = false)
    {
        std::lock_guard lock{ s_policyMutex };
        return s_observations.Take(retainSnapshot && s_snapshot ? s_snapshot->sources : 0);
    }

    inline void RecordObservedPolicyHives(uint32_t sources)
    {
        std::lock_guard lock{ s_policyMutex };
        s_observations.Record(sources);
    }

    inline bool ConsumePolicyChange(WatchBinding previous, WatchBinding current, HKEY root, uint32_t modelSources)
    {
        std::lock_guard lock{ s_policyMutex };
        s_observations.Record(modelSources);
        return s_observations.ConsumeChange(previous, current, root);
    }

    inline std::optional<DWORD> _ReadDwordPolicy(const wchar_t* valueName, uint32_t& sources)
    {
        for (const auto key : { HKEY_LOCAL_MACHINE, HKEY_CURRENT_USER })
        {
            DWORD value{};
            DWORD size = sizeof(value);
            if (RegGetValueW(key, PolicyRegKey, valueName, RRF_RT_REG_DWORD, nullptr, &value, &size) == ERROR_SUCCESS)
            {
                sources |= HiveBit(key);
                return value;
            }
        }
        return std::nullopt;
    }

    inline std::optional<std::set<std::wstring, CaseInsensitiveLess>> _ReadMultiSzPolicy(const wchar_t* valueName, uint32_t& sources)
    {
        for (const auto key : { HKEY_LOCAL_MACHINE, HKEY_CURRENT_USER })
        {
            DWORD bufferSize = 0;
            auto result = RegGetValueW(key, PolicyRegKey, valueName, RRF_RT_REG_MULTI_SZ, nullptr, nullptr, &bufferSize);
            if (result != ERROR_SUCCESS || bufferSize == 0)
            {
                continue;
            }

            std::vector<wchar_t> buffer(bufferSize / sizeof(wchar_t));
            result = RegGetValueW(key, PolicyRegKey, valueName, RRF_RT_REG_MULTI_SZ, nullptr, buffer.data(), &bufferSize);
            if (result != ERROR_SUCCESS)
            {
                continue;
            }

            std::set<std::wstring, CaseInsensitiveLess> values;
            for (auto p = buffer.data(); *p;)
            {
                const auto len = wcslen(p);
                values.emplace(p, len);
                p += len + 1;
            }
            sources |= HiveBit(key);
            return values;
        }
        return std::nullopt;
    }

    inline PolicyState _DwordToPolicyState(std::optional<DWORD> val)
    {
        if (!val.has_value())
        {
            return PolicyState::NotConfigured;
        }
        return *val != 0 ? PolicyState::Allowed : PolicyState::Blocked;
    }

    // ── Public API ──────────────────────────────────────────────────────

    // (Re-)read all agent GPO values from the registry and cache them.
    // Called once at startup and again on settings reload.
    inline void Reload()
    {
        auto snap = std::make_shared<PolicySnapshot>();
        std::lock_guard lock{ s_policyMutex };
        snap->allowedAgents = _ReadMultiSzPolicy(L"AllowedAgents", snap->sources);
        snap->customAgents = _DwordToPolicyState(_ReadDwordPolicy(L"AllowCustomAgents", snap->sources));
        snap->autoFix = _DwordToPolicyState(_ReadDwordPolicy(L"AllowAutoFix", snap->sources));
        snap->agentSessionHooks = _DwordToPolicyState(_ReadDwordPolicy(L"AllowAgentSessionHooks", snap->sources));
        snap->yoloMode = _DwordToPolicyState(_ReadDwordPolicy(L"AllowAutomaticApproval", snap->sources));
        s_observations.Record(snap->sources);
        s_snapshot = std::move(snap);
        s_loaded.store(true, std::memory_order_release);
    }

    // Return a thread-safe, immutable view of the cached policy.
    // No deep copy — callers share the same const snapshot.
    inline std::shared_ptr<const PolicySnapshot> _GetSnapshot()
    {
        if (!s_loaded.load(std::memory_order_acquire))
        {
            // Lazy-init: this DLL's cache was never populated. Read the
            // registry now so callers always get real policy data even if
            // nobody called Reload() in this DLL's context.
            Reload();
        }
        std::lock_guard lock{ s_policyMutex };
        return s_snapshot;
    }

    // Query cached policy. Thread-safe — returns data from the last Reload().
    inline bool IsAgentAllowed(std::wstring_view agentId)
    {
        const auto snap = _GetSnapshot();
        if (!snap->allowedAgents.has_value())
        {
            return true; // Not configured — all allowed
        }
        return snap->allowedAgents->find(agentId) != snap->allowedAgents->end();
    }

    inline bool IsCustomAgentAllowed()
    {
        return _GetSnapshot()->customAgents != PolicyState::Blocked;
    }

    inline bool IsAutoFixAllowed()
    {
        return _GetSnapshot()->autoFix != PolicyState::Blocked;
    }

    inline bool IsAgentSessionHooksAllowed()
    {
        return _GetSnapshot()->agentSessionHooks != PolicyState::Blocked;
    }

    inline bool IsYoloModeAllowed()
    {
        return _GetSnapshot()->yoloMode != PolicyState::Blocked;
    }

    // Expose raw policy state for UI to distinguish "not configured" from "allowed".
    inline PolicyState GetCustomAgentPolicy()
    {
        return _GetSnapshot()->customAgents;
    }

    inline PolicyState GetAutoFixPolicy()
    {
        return _GetSnapshot()->autoFix;
    }

    // ── Test-only seam ──────────────────────────────────────────────────
    //
    // Replace this DLL's cached snapshot with a caller-supplied one and
    // mark the cache as loaded so production code paths see it. Used by
    // unit tests to exercise the policy-aware getters without touching
    // the user's registry. NOT for production use.
    //
    // Because each consuming DLL has its own inline-static cache, this
    // helper only patches the DLL that compiled the call. To exercise
    // EffectiveAcpAgent / EffectiveDelegateAgent (which live in the
    // SettingsModel DLL), call through GlobalAppSettings::_TestHookSetAgentPolicy.
    inline void SetSnapshotForTest(std::shared_ptr<const PolicySnapshot> snap)
    {
        std::lock_guard lock{ s_policyMutex };
        s_snapshot = std::move(snap);
        s_loaded.store(true, std::memory_order_release);
    }

    // Drop the test snapshot so the next call lazy-loads from the real
    // registry again. Tests should call this in cleanup.
    inline void ResetForTest()
    {
        std::lock_guard lock{ s_policyMutex };
        s_snapshot.reset();
        s_loaded.store(false, std::memory_order_release);
    }

    inline PolicyState GetAgentSessionHooksPolicy()
    {
        return _GetSnapshot()->agentSessionHooks;
    }

    inline PolicyState GetYoloModePolicy()
    {
        return _GetSnapshot()->yoloMode;
    }

    // Whether AllowedAgents policy is configured at all (for UI lock indicators).
    inline bool IsAllowedAgentsPolicyConfigured()
    {
        return _GetSnapshot()->allowedAgents.has_value();
    }

    // Return the current snapshot (for advanced consumers).
    inline std::shared_ptr<const PolicySnapshot> GetSnapshot()
    {
        return _GetSnapshot();
    }
}
