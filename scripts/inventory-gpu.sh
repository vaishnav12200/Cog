#!/bin/sh
# Read-only inventory; run on the host, not inside a tenant sandbox.
set -eu
uname -srmo
rustc --version
nvidia-smi --query-gpu=name,driver_version,memory.total,pci.bus_id --format=csv
lspci -nnk -d ::0300
cat /proc/driver/nvidia/version
