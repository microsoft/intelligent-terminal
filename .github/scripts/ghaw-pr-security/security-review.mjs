// Checkout adapter; native staging installs the trusted validator itself beside the hosted scripts.
export * from '../../skills/pr-security/scripts/security-review.mjs';
export const repositoryValidatorSource = new URL('../../skills/pr-security/scripts/security-review.mjs', import.meta.url);
