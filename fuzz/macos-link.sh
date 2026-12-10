#!/bin/sh
# The C compiler as linker, letting a dylib leave symbols undefined; see
# .cargo/config.toml. Executables link as usual.
for arg; do
    if [ "$arg" = "-dynamiclib" ]; then
        exec cc "$@" -Wl,-undefined,dynamic_lookup
    fi
done
exec cc "$@"
