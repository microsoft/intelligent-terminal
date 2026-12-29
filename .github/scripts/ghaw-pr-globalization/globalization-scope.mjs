// Hosted opt-in review covers known text, locale and direction boundaries.
// Include both sides of moves; a path hit requires source judgment, not a finding.
const textBoundaries = [
    // UTF-8 CLI title matching, command palette and rendered agent text.
    /^src\/tools\/wtcli\/main\.cpp$/,
    /^src\/cascadia\/(?:RichTabProviders\/[^/]+\.ps1|TerminalApp\/(?:(?:AgentUsage|CommandPalette)\.(?:cpp|xaml)|TabStrip\.xaml))$/,
    // Locale IDs/direction and shared character width/decoding.
    /^src\/cascadia\/(?:TerminalSettingsEditor\/LaunchViewModel\.(?:cpp|h)|inc\/RtlHelper\.h|ut_app\/RtlHelperTests\.cpp)$/,
    /^src\/(?:inc\/(?:til\/unicode\.h|unicode\.hpp)|til\/ut_til\/UnicodeTests\.cpp|types\/unicode_width_overrides\.xml)$/,
    /^src\/(?:buffer|terminal\/parser|terminal\/adapter)\/.+\.(?:cpp|h)$/,
    /^tools\/wta\/src\/(?:ui\/input|text_selection|transcript_selection|rtl|protocol\/acp\/(?:prompt_context|spawn))\.rs$/,
];
export function globalizationScope(files) {
    return [...new Set(files.flatMap(file => [file.filename, file.previous_filename])
        .filter(path => typeof path === 'string' && textBoundaries.some(boundary => boundary.test(path))))];
}
