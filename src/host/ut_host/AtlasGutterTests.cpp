// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#include "precomp.h"
#include "WexTestClass.h"
#include "../../renderer/atlas/BottomGutter.h"

using namespace Microsoft::Console::Render::Atlas;
using namespace WEX::TestExecution;

class AtlasGutterTests
{
    TEST_CLASS(AtlasGutterTests);

    TEST_METHOD(LastRowCoverage)
    {
        constexpr uint32_t red = 0xff0000ff;
        constexpr uint32_t blue = 0xffff0000;
        for (const auto bg : { 0u, 0xff202020u })
        {
            // Two rows of three cells, each padded to four.
            uint32_t pixels[]{ bg, bg, bg, bg, red, bg, blue, bg };
            const auto extend = [&]() { return ShouldExtendBottom(pixels, 4, 3, 2, bg, false); };
            VERIFY_IS_FALSE(extend());
            VERIFY_IS_TRUE(ShouldExtendBottom(pixels, 4, 3, 2, bg, true));
            pixels[5] = red;
            VERIFY_IS_TRUE(extend());
            pixels[6] = bg;
            VERIFY_IS_FALSE(extend());
            pixels[6] = red;
            VERIFY_IS_TRUE(extend());
            pixels[4] = bg;
            VERIFY_IS_FALSE(extend());
            pixels[5] = pixels[6] = bg;
            VERIFY_IS_FALSE(extend());
            VERIFY_IS_FALSE(ShouldExtendBottom(pixels, 4, 1, 2, bg, false));
            pixels[4] = blue;
            VERIFY_IS_TRUE(ShouldExtendBottom(pixels, 4, 1, 2, bg, false));
        }
        VERIFY_IS_FALSE(ShouldExtendBottom({}, 0, 0, 1, 0, false));
        VERIFY_IS_FALSE(ShouldExtendBottom({}, 0, 1, 0, 0, true));
    }

    TEST_METHOD(BottomStripPresentation)
    {
        RECT rects[2]{ { 0, 80, 120, 100 } };
        VERIFY_ARE_EQUAL(1u, IncludeBottomGutter(rects, 100, 120, 107));
        VERIFY_ARE_EQUAL(107L, rects[0].bottom);

        // Reverse scrolling exposes only the top row, but also changes the last row.
        rects[0] = { 0, 0, 120, 20 };
        VERIFY_ARE_EQUAL(2u, IncludeBottomGutter(rects, 100, 120, 107));
        VERIFY_ARE_EQUAL(20L, rects[0].bottom);
        VERIFY_ARE_EQUAL(0L, rects[1].left);
        VERIFY_ARE_EQUAL(100L, rects[1].top);
        VERIFY_ARE_EQUAL(120L, rects[1].right);
        VERIFY_ARE_EQUAL(107L, rects[1].bottom);
        VERIFY_ARE_EQUAL(1u, IncludeBottomGutter(rects, 100, 120, 100));

        rects[0] = { 0, 80, 120, 103 };
        VERIFY_ARE_EQUAL(1u, IncludeBottomGutter(rects, 100, 120, 107));
        VERIFY_ARE_EQUAL(107L, rects[0].bottom);
    }
};
