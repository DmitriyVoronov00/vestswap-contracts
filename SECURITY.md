# Security

These contracts hold other people's vesting. If you find a way to take, lock or
misdirect funds, or to block a sale or a distribution, please report it privately.

## Reporting

Use GitHub's private vulnerability reporting: the **Security** tab of this repository →
**Report a vulnerability**. Please do not open a public issue or pull request for it.

A useful report contains:

- the affected contract and message;
- the steps or a failing test that shows the problem;
- what an attacker gains and what it costs them.

## Scope

In scope: the `market` and `vault` contracts in this repository.

Out of scope: the Gonka chain itself and its vesting module, wallets, and any website or
script that only builds messages for these contracts.

The guarantees the contract is meant to give, and its known limitations, are listed in
the "Protection" and "Known limits" sections of `README.md`; the attack routes already tried, with their tests,
are in `THREAT_MODEL.md`. A report that breaks one of those guarantees is
exactly what we are looking for.
