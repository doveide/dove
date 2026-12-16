# Third-party code in dove-binary

## Zword

The engine itself is vendored in `vendor/zword` (see `vendor/README.md`).

`src/wire/` (the tools' typed requests and replies) is ported from Zword's
desktop client, `gui/src/mcp` of Zword 0.2.2,
<https://github.com/sai2fast/zword>, commit
`026c080ccff0c80c4023cdc96660af9fa3804e20`: the reply readers, their
validation and their tests, adapted to dove (no GUI toolkit, dove's names).
`src/wire/text.rs` ports `gui/src/theme/text.rs` (`display_label`,
`display_line`, `display_text`) and `gui/src/mcp/text.rs`.

`tests/fixtures/switch-O0.dll` is Zword's
`tests/fixtures/pe_clang_switch/switch-O0.dll` (see
`tests/fixtures/README.md`).

Zword is licensed under the Apache License 2.0
(`vendor/zword/LICENSE`, <http://www.apache.org/licenses/LICENSE-2.0>).
