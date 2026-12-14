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
