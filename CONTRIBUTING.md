# Contributing to VestSwap contracts

Thank you for reading the code. Reviews, questions and proposals are welcome.

## How to take part

- **Question or idea** — open an issue. Describe the situation and what you expect to
  happen; a concrete scenario with numbers helps most.
- **Bug that puts funds at risk** — do not open a public issue. Follow `SECURITY.md`.
- **Code change** — open a pull request against `main`. For anything beyond a small fix,
  open an issue first so the approach can be agreed before you write code.

## Ground rules for changes

- Everything is written in English: code, comments, error strings, test names, docs.
- Every change to contract logic comes with a test. Pricing and fee maths are tested in
  `market/src/pricing.rs`; behaviour is tested as an end-to-end scenario in
  `market/tests/market.rs`.
- Rounding always favours the contract's solvency: prices round up, accruals round down.
  A change that touches arithmetic must say which way it rounds and why.
- The market has no owner, no admin and no upgrades. Proposals that add a privileged role
  or a mutable parameter need a strong reason and will be discussed in an issue first.
- Keep the vault minimal: it holds one slot's vesting and obeys only the market.
- Do not add dependencies without need; each one is audit surface.
- A change to a message, a query or an event attribute is a breaking change for every
  interface built on the contract. Call it out in the pull request description.

## Running the checks

```sh
cargo test
```

The same tests and a wasm build run automatically on every pull request. To produce the
reproducible release build, see "Mainnet launch" in `README.md`.

## Licence

By contributing you agree that your contribution is licensed under Apache-2.0, the
licence of this repository.
