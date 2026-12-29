import assert from 'node:assert/strict';
import test from 'node:test';
import { globalizationScope } from '../globalization-scope.mjs';

test('locale preservation and Unicode matching route; documentation alone does not', () => {
    const locale = 'tools/wta/src/protocol/acp/prompt_context.rs';
    const matching = 'src/tools/wtcli/main.cpp';
    const mirrored = 'src/cascadia/TerminalApp/TabStrip.xaml';
    const docs = 'doc/usage.md';
    assert.deepEqual(globalizationScope([{ filename: locale }]), [locale]);
    assert.deepEqual(globalizationScope([{ filename: docs, previous_filename: matching }]), [matching]);
    assert.deepEqual(globalizationScope([{ filename: mirrored }]), [mirrored]);
    assert.deepEqual(globalizationScope([{ filename: docs }]), []);
});
