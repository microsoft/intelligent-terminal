// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#pragma once

// A standalone client can be launched by a different brand of Terminal.
#define WT_PROTOCOL_RELEASE "A2E4F6B8-1C3D-4E5F-A6B7-C8D9E0F1A2B3"
#define WT_PROTOCOL_PREVIEW "B3F5A7C9-2D4E-4F6A-B7C8-D9E0F1A2B3C4"
#define WT_PROTOCOL_CANARY "C4A6B8D0-3E5F-4A7B-C8D9-E0F1A2B3C4D5"
#define WT_PROTOCOL_DEV "D5B7C9E1-4F6A-4B8C-D9E0-F1A2B3C4D5E6"

#if defined(WT_BRANDING_RELEASE)
#define __CLSID_TerminalProtocolServer WT_PROTOCOL_RELEASE
#elif defined(WT_BRANDING_PREVIEW)
#define __CLSID_TerminalProtocolServer WT_PROTOCOL_PREVIEW
#elif defined(WT_BRANDING_CANARY)
#define __CLSID_TerminalProtocolServer WT_PROTOCOL_CANARY
#else
#define __CLSID_TerminalProtocolServer WT_PROTOCOL_DEV
#endif

struct __declspec(uuid(__CLSID_TerminalProtocolServer)) TerminalProtocolComServer;

inline constexpr wchar_t TerminalProtocolFactoryWindow[] = L"WT.Protocol.Factory." __CLSID_TerminalProtocolServer;
inline constexpr wchar_t TerminalReadWorkerToken[] = L"wtcli.read-worker";
