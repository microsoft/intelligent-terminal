// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.
#pragma once
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#define ITU_ABI_VERSION 1u
#define ITU_OK 0
#define ITU_NO_UPDATE 1
#define ITU_BUFFER_TOO_SMALL 2
#define ITU_INVALID_ARGUMENT (-1)
#define ITU_FAILED (-2)

// A context has one owner; serialize calls and destroy it exactly once.
// Check retains its candidate. Prepare stages/verifies; Start waits for Ready.
// Commit only after final quit acceptance. Destruction cancels uncommitted work.
// UTF-8 output is caller-owned; required includes NUL. No partial buffer writes.
uint32_t __stdcall itu_abi_version(void);
int32_t __stdcall itu_create(uint32_t abi_version, void** context);
int32_t __stdcall itu_check(void* context);
int32_t __stdcall itu_version(void* context, char* buffer, size_t capacity, size_t* required);
int32_t __stdcall itu_prepare(void* context);
int32_t __stdcall itu_start(void* context);
int32_t __stdcall itu_commit(void* context);
int32_t __stdcall itu_cancel(void* context);
void __stdcall itu_destroy(void* context);

// Background staging is independent of the manual UI. Startup returns ITU_OK
// only if the helper has committed to replay this invocation; otherwise launch
// normally. Call startup before creating sessions and before STA initialization.
int32_t __stdcall itu_refresh_automatic(void);
int32_t __stdcall itu_start_automatic(int32_t show);

#ifdef __cplusplus
}
#endif
