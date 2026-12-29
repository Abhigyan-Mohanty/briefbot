#!/usr/bin/env bash
# Run the local LLM (llama-server) in the foreground with the settings in tune.toml.
# You normally don't need this: brief starts and stops the model itself.
#   ./start-llm.sh                      settings from tune.toml
#   ./start-llm.sh --profile fast       a profile from tune.toml
#   ./start-llm.sh --set server.threads=3 -- --verbose    overrides, then raw llama-server flags
DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
exec "$DIR/brief" llm "$@"
