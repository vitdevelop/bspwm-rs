## What changes, and why

<!-- What could go wrong before, or what is possible now? "Fixes #12" closes an issue. -->

## How you tested it

<!-- For the compositor: in a virtual machine or on a real computer, and what you did there. Say what you could not test. -->

## Checklist

<!-- Delete what does not apply. -->

- [ ] `cargo test --workspace` and `cargo clippy --workspace --all-targets` are clean (for the compositor also with `-p bsp-compositor --no-default-features --features real`)
- [ ] The *Public functions* table of the crate's document and `CHANGELOG.md` are up to date
- [ ] New commands and settings are in `docs/man`, and in the guides if users see them
