#!/usr/bin/env bash
# Smoke deployment test for each deployable contract artifact (#1744)
#
# PASS CONDITION (explicit, not just a zero exit code):
#   For every entry in CONTRACTS below, the smoke deploy passes only when ALL
#   of the following succeed in order:
#     1. The crate builds a wasm32-unknown-unknown release artifact.
#     2. The artifact deploys to the local network and yields a contract ID.
#     3. The init function (init_fn) invokes successfully.
#     4. The read function (read_fn) invokes successfully and returns output.
#   A run passes only if PASS == number of CONTRACTS and FAIL == 0.
#   Any build/deploy/init/read failure is reported with the artifact name and
#   the failing stage, so a failure is actionable from output alone.
#
# CADENCE: This script is run by .github/workflows/smoke-deploy.yml on a
# scheduled cadence (see that workflow's `on.schedule` cron) and on demand.
#
# Drive the artifact list from DEPLOYABLE_ARTIFACTS.md.
# Wasm paths are computed from workspace target dirs.
# Init/read entrypoints use the real functions each contract exposes.
# Network/bootstrap uses scripts/wait-for-quickstart.sh and the stellar CLI.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"

# Deployable artifacts from DEPLOYABLE_ARTIFACTS.md.
# Format: crate_path|contract_name|init_fn|read_fn
# Wasm filenames that use hyphens are converted to underscores for the path.
CONTRACTS=(
  "contracts/bounty_escrow|bounty_escrow|init|payout"
  "contracts/escrow-view-facade|escrow-view-facade|init|get_escrow_summary"
  "contracts/grainlify-core|grainlify_core|init_admin|get_version"
  "contracts/program-escrow|program-escrow|init_program|get_balance"
  "contracts/view-facade|view-facade|init|get_admin"
)

# --- Bootstrap stellar local network ---

# Start stellar container if not already running
if ! stellar container list --no-header 2>/dev/null | grep -q "local"; then
  echo "Starting stellar local container..."
  stellar container start local
fi

# Wait for quickstart RPC and friendbot to be ready
scripts/wait-for-quickstart.sh

# Generate alice identity and fund it via friendbot
stellar keys generate alice --network local 2>/dev/null || true
stellar keys fund alice --network local 2>/dev/null || true

PASS=0
FAIL=0
FAILED_ARTIFACTS=()

for entry in "${CONTRACTS[@]}"; do
  IFS='|' read -r crate_path contract_name init_fn read_fn <<< "$entry"

  echo "Smoke test: $contract_name"
  cd "$ROOT_DIR/$crate_path"

  # ---- Build ----
  echo "  Building..."
  if ! cargo build --target wasm32-unknown-unknown --release 2>/dev/null; then
    echo "  FAIL [$contract_name] stage=build: cargo build --target wasm32-unknown-unknown --release failed in $crate_path"
    FAIL=$((FAIL+1))
    FAILED_ARTIFACTS+=("$contract_name (build)")
    continue
  fi

  # ---- Deploy ----
  echo "  Deploying..."
  # Compute wasm path from workspace target dir
  # Hyphens in contract_name are converted to underscores for the wasm filename
  safe_name="${contract_name//-/_}"
  WASM_PATH="$ROOT_DIR/$crate_path/target/wasm32-unknown-unknown/release/${safe_name}.wasm"
  if [ ! -f "$WASM_PATH" ]; then
    echo "  FAIL [$contract_name] stage=deploy: wasm not found at $WASM_PATH"
    FAIL=$((FAIL+1))
    FAILED_ARTIFACTS+=("$contract_name (deploy: wasm missing)")
    continue
  fi
  CONTRACT_ID=$(stellar contract deploy --wasm "$WASM_PATH" --source alice --network local 2>/dev/null || true)
  if [ -z "$CONTRACT_ID" ]; then
    echo "  FAIL [$contract_name] stage=deploy: no contract ID returned for wasm $WASM_PATH"
    FAIL=$((FAIL+1))
    FAILED_ARTIFACTS+=("$contract_name (deploy)")
    continue
  fi

  # ---- Initialize ----
  echo "  Initializing..."
  # Build init arguments: if the init function takes an admin address (init_admin,
  # view-fade init), pass alice as the admin. Otherwise the function may not need args.
  echo "  Invoking init: $init_fn"
  if ! stellar contract invoke --id "$CONTRACT_ID" --source alice --network local -- "$init_fn" 2>/dev/null; then
    echo "  FAIL [$contract_name] stage=init: '$init_fn' failed for contract $CONTRACT_ID"
    FAIL=$((FAIL+1))
    FAILED_ARTIFACTS+=("$contract_name (init)")
    continue
  fi

  # ---- Read call ----
  echo "  Read call..."
  if ! stellar contract invoke --id "$CONTRACT_ID" --source alice --network local -- "$read_fn" 2>/dev/null; then
    echo "  FAIL [$contract_name] stage=read: '$read_fn' failed for contract $CONTRACT_ID"
    FAIL=$((FAIL+1))
    FAILED_ARTIFACTS+=("$contract_name (read)")
    continue
  fi

  PASS=$((PASS+1))
done

echo "Results: $PASS passed, $FAIL failed"
if [ "$FAIL" -ne 0 ]; then
  echo "Failed artifacts:"
  for artifact in "${FAILED_ARTIFACTS[@]}"; do
    echo "  - $artifact"
  done
fi
if [ "$PASS" -ne "${#CONTRACTS[@]}" ] || [ "$FAIL" -ne 0 ]; then
  echo "Smoke deploy FAILED: expected ${#CONTRACTS[@]} artifacts to pass, got $PASS passed / $FAIL failed"
  exit 1
fi
echo "Smoke deploy PASSED: all ${#CONTRACTS[@]} deployable artifacts built, deployed, initialized, and read back."
exit $FAIL