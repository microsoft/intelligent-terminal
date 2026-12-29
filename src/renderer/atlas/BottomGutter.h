// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#pragma once

#include <algorithm>
#include <cstdint>
#include <span>

namespace Microsoft::Console::Render::Atlas
{
    inline bool ShouldExtendBottom(std::span<const uint32_t> bitmap, size_t stride, size_t columns, size_t rows, uint32_t background, bool isAlternateBuffer) noexcept
    {
        if (!columns || !rows)
        {
            return false;
        }
        if (isAlternateBuffer)
        {
            return true;
        }

        // Preserve full-width status bars, but don't stretch individual prompt segments.
        const auto lastRow = bitmap.subspan((rows - 1) * stride, columns);
        return std::find(lastRow.begin(), lastRow.end(), background) == lastRow.end();
    }

    inline UINT IncludeBottomGutter(RECT (&rects)[2], LONG gridHeight, LONG width, LONG height) noexcept
    {
        if (gridHeight >= height)
        {
            return 1;
        }
        if (rects[0].bottom >= gridHeight)
        {
            rects[0].left = 0;
            rects[0].right = width;
            rects[0].bottom = height;
            return 1;
        }

        // When scrolling down, the exposed rows are at the top, disjoint from the gutter.
        rects[1] = { 0, gridHeight, width, height };
        return 2;
    }
}
