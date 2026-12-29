export function verifySnapshot(pr, expected, repository) {
    if (!Number.isSafeInteger(expected?.number) || expected.number < 1 ||
        ![expected.head?.sha, expected.base?.sha].every(value => /^[0-9a-f]{40}$/.test(value ?? '')) ||
        !Number.isSafeInteger(repository?.id) || typeof repository.full_name !== 'string')
        throw Error('Invalid review identity.');
    for (const candidate of [expected, pr]) {
        if (candidate?.number !== expected.number || candidate.state !== 'open' || candidate.draft !== false ||
            candidate.head?.sha !== expected.head.sha || candidate.base?.sha !== expected.base.sha ||
            candidate.head?.ref !== expected.head.ref || candidate.base?.ref !== expected.base.ref ||
            candidate.head?.repo?.id !== repository.id || candidate.base?.repo?.id !== repository.id ||
            candidate.head?.repo?.full_name !== repository.full_name ||
            candidate.base?.repo?.full_name !== repository.full_name)
            throw Error('PR is stale, draft, closed or outside the admitted repository.');
    }
}
