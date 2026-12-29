// Shared by PR CI publication and accessibility admission; no inference here.
export function relevantPath(path) {
  return /^src\/cascadia\/(TerminalApp|TerminalControl|TerminalSettingsEditor|WindowsTerminal|WindowsTerminal_UIATests|UIMarkdown|LocalTests_TerminalApp)\//.test(path) ||
    /(^|\/)\.github\//.test(path) || /^test\/accessibility\//.test(path) ||
    path === 'build/scripts/Get-DependenciesFromAppxRecipe.ps1' ||
    ['build/scripts/ci-accessibility-payload.py', 'build/scripts/ci-accessibility-scope.mjs',
      'build/scripts/test_ci_accessibility_payload.py'].includes(path) ||
    /(^|\/)(AGENTS\.md|CLAUDE\.md|GEMINI\.md|copilot-instructions\.md|SKILL\.md|[^/]+\.instructions\.md|[^/]+\.agent\.md|\.mcp\.json)$/.test(path) ||
    /(^|\/)\.(claude|copilot|agents|gemini)\//.test(path);
}

// The native smoke selector is deliberately narrower than source review.
// Only known documentation paths are unrelated; do not skip a source path
// merely because CI did not scan a surface or recognize its UI impact.
export function accessibilityReviewPath(path) {
  if (['CODE_OF_CONDUCT.md', 'CONTRIBUTING.md', 'PRIVACY.md', 'README.md', 'SUPPORT.md'].includes(path)) return false;
  return relevantPath(path) ||
    !/^doc\/(?:[^/\\\x00-\x1f]+\/)*[^/\\\x00-\x1f]+\.md$/.test(path) ||
    path.split('/').some(part => part === '.' || part === '..');
}
