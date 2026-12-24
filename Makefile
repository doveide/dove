# Local build-and-install shortcuts for macOS and Linux.
# Delegates to `cargo xtask` so Windows uses the exact same implementation:
#   cargo xtask install | cargo xtask update | cargo xtask uninstall

.PHONY: install update uninstall help

TRUTHY := 1 true TRUE yes YES on ON

XTASK_FLAGS :=
ifneq ($(strip $(PREFIX)),)
XTASK_FLAGS += --prefix '$(PREFIX)'
endif
ifneq ($(strip $(APP_DIR)),)
XTASK_FLAGS += --app-dir '$(APP_DIR)'
endif
ifneq ($(strip $(BINARY)),)
XTASK_FLAGS += --binary '$(BINARY)'
endif
ifneq ($(filter $(TRUTHY),$(DEBUG)),)
XTASK_FLAGS += --debug
endif
ifneq ($(filter $(TRUTHY),$(NATIVE)),)
XTASK_FLAGS += --native
endif
ifneq ($(filter $(TRUTHY),$(WITH_CLI)),)
XTASK_FLAGS += --with-cli
endif
ifneq ($(filter $(TRUTHY),$(KEEP_EXISTING)),)
XTASK_FLAGS += --keep-existing
endif
ifneq ($(filter $(TRUTHY),$(DRY_RUN)),)
XTASK_FLAGS += --dry-run
endif

install:
	cargo xtask install $(XTASK_FLAGS) $(ARGS)

update:
	cargo xtask update $(XTASK_FLAGS) $(ARGS)

uninstall:
	cargo xtask uninstall $(XTASK_FLAGS) $(ARGS)

help:
	cargo xtask help
