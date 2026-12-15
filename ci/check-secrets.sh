#!/usr/bin/env bash
# Varredura de segredos nos arquivos versionados (ou nos passados como
# argumento). Reprova chave de API de provedor de modelo ou da AWS.
#
#   bash ci/check-secrets.sh            # arquivos do git
#   bash ci/check-secrets.sh <arquivo>  # só estes
set -euo pipefail
PATTERNS=(
  'AIza[0-9A-Za-z_-]{35}'          # Google (Gemini, AI Studio)
  'sk-ant-[0-9A-Za-z_-]{20,}'      # Anthropic
  'sk-(proj-)?[0-9A-Za-z_-]{32,}'  # OpenAI
  'AKIA[0-9A-Z]{16}'               # AWS
)
if [ "$#" -gt 0 ]; then files=("$@"); else mapfile -t files < <(git ls-files); fi
found=0
for f in "${files[@]}"; do
  [ -f "$f" ] || continue
  for p in "${PATTERNS[@]}"; do
    if grep -nEI "$p" "$f" >/dev/null 2>&1; then
      echo "segredo provável em $f (padrão $p)" >&2
      found=1
    fi
  done
done
[ "$found" -eq 0 ] && echo "Nenhum segredo encontrado."
exit "$found"
