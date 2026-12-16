# Fixtures

`switch-O0.dll` is Zword's `tests/fixtures/pe_clang_switch/switch-O0.dll`
(Zword 0.2.2, commit 026c080, Apache-2.0; see `vendor/zword/LICENSE`): a
2.5 KB x64 PE built with Clang 20.1.2 and LLD 20.1.2 from this C, without a
C runtime. It is inspected as data only.

```c
__declspec(dllexport) unsigned adjust_sample(unsigned channel, unsigned reading)
{
    switch (channel & 7u) {
        case 0: return reading | 0x52u;
        case 1: return reading * 11u;
        case 2: return reading - 57u;
        case 3: return reading & 0x733u;
        case 4: return reading ^ 0x2914u;
        case 5: return reading * (reading + 2u);
        case 6: return reading + 91u;
        default: return reading >> 5;
    }
}
```

`adjust_sample` starts at `0x180001000`.

SHA-256: `8110a9981c1bec42bd086ebd2a20cdf540735294ff9afbc0491dbb2c0e62d8f4`

`inspect-switch.json` is the engine's `inspect_artifact` reply for it
(`include_headers`, `untrusted_text` dropped; minified), and
`ir-switch-adjust.json` the IR document of `adjust_sample` as
`read_semantic_document` returns it once decoded (minified): the Go to
resolver's segment table and the IR printer are tested on them.

`graph-switch-0.json`, `graph-switch-1.json` and `graph-switch-2.json` are the
engine's replies (minified) to `read_pinned_function` for `adjust_sample` in
`switch-O0.dll`, on the `graph_artifact_id` its `decompile` names, 4 blocks a
page: the graph parser and the Binary view's graph layout are tested on them.

`patch-call.exe` is built from `patch-call.c` (ours, beside it): a 2 KB
x64 PE with no C runtime whose exported `read_mark` (at `0x140001000`)
calls `CreateFileW`, `ReadFile` and `CloseHandle` through the import table.
The patch tests type over its `CreateFileW` call (`ff 15 a3 10 00 00`, 6
bytes, at `0x14000102f`). Built with llvm-mingw's Clang 22.1.8 and LLD:

```sh
clang --target=x86_64-w64-mingw32 -O1 -nostdlib -fno-stack-protector \
  -fno-asynchronous-unwind-tables -Wl,--entry=start -Wl,--subsystem,console \
  -Wl,--no-insert-timestamp -s patch-call.c -lkernel32 -o patch-call.exe
```

The build is reproducible; its PE CheckSum is 0 (not set by the linker).

SHA-256: `81662f65f533affc8677a5b069c3c689c174cd9b776f0bc69c6384cdfe303840`
