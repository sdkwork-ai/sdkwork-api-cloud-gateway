#!/usr/bin/env bash
# docker-release.sh — one-command OEM/container release (MODULE_BIN_SPEC.md §4.10).
SDKWORK_ENTRY="docker-release"
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/lib/bootstrap.sh"
