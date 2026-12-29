#!/usr/bin/env bash
# Gera e confere a chave do updater NO PC DO DONO (project/RELEASE.md, "Trocar a chave do updater").
#   bash .github/release/updater-key.sh gerar          gera, copia para o pendrive e testa a cópia
#   bash .github/release/updater-key.sh testar ARQUIVO testa a chave restaurada do gerenciador
# Precisa de Docker. A chave nunca entra num contêiner com rede.
set -euo pipefail

IMAGE=node@sha256:2cf067cfed83d5ea958367df9f966191a942351a2df77d6f0193e162b5febfc0
repo=$(cd "$(dirname "$0")/../.." && pwd)
dir="${UPDATER_KEY_DIR:-$HOME/anchor-updater-key}"

die() { echo "ERRO: $*" >&2; exit 1; }

usage() { die "uso: updater-key.sh gerar | testar ARQUIVO_DA_CHAVE"; }
case "${1:-}" in gerar) [ $# = 1 ] || usage ;; testar) [ $# = 2 ] || usage ;; *) usage ;; esac
command -v docker > /dev/null || die "falta o Docker"

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
mkdir "$tmp/cli" "$tmp/work"
cp "$repo/desktop/package.json" "$repo/desktop/package-lock.json" "$tmp/cli/"

echo "Instalando o assinador do Tauri (versão do package-lock.json)..."
docker run --rm --user "$(id -u):$(id -g)" -e HOME=/tmp -v "$tmp/cli:/cli" -w /cli "$IMAGE" \
  npm ci --ignore-scripts --legacy-peer-deps --no-audit --no-fund > "$tmp/npm.log" 2>&1 \
  || { tail -20 "$tmp/npm.log" >&2; die "npm ci falhou"; }

tty=(); if [ -t 0 ]; then tty=(-t); fi
# Contêiner sem rede; `$1` é a pasta montada em /k, o resto é o comando.
offline() {
  local keys=$1; shift
  local term=("${tty[@]}")
  # Com a entrada fora do terminal, `docker run -t` falha antes de rodar o comando.
  [ -t 0 ] || term=()
  docker run --rm -i "${term[@]}" --network none --user "$(id -u):$(id -g)" -e HOME=/tmp \
    -v "$tmp/cli:/cli:ro" -v "$keys:/k:ro" -v "$tmp/work:/work" -w /work "$IMAGE" "$@"
}
tauri=/cli/node_modules/.bin/tauri

# Assina um arquivo de prova com a chave `$1/$2` e confere com a chave pública `$3`.
check_key() {
  local keys=$1 name=$2 pub=$3
  printf 'prova\n' > "$tmp/work/prova"
  rm -f "$tmp/work/prova.sig"
  if offline "$keys" "$tauri" signer sign -f "/k/$name" -p '' prova < /dev/null > /dev/null 2>&1; then
    die "a chave não tem senha: apague-a e gere outra com senha"
  fi
  rm -f "$tmp/work/prova.sig"
  echo "Digite a senha da chave para o teste de assinatura."
  offline "$keys" "$tauri" signer sign -f "/k/$name" prova || die "não assinou (senha errada ou arquivo danificado)"
  cp "$pub" "$tmp/work/chave.pub"
  offline "$keys" node -e '
    const fs = require("fs"), crypto = require("crypto");
    const lines = f => Buffer.from(fs.readFileSync(f, "utf8").trim(), "base64").toString().split("\n");
    const pub = Buffer.from(lines("chave.pub")[1], "base64");
    const sig = Buffer.from(lines("prova.sig")[1], "base64");
    const key = crypto.createPublicKey({ format: "der", type: "spki",
      key: Buffer.concat([Buffer.from("302a300506032b6570032100", "hex"), pub.subarray(10)]) });
    const hash = crypto.createHash("blake2b512").update(fs.readFileSync("prova")).digest();
    if (!sig.subarray(2, 10).equals(pub.subarray(2, 10)) || !crypto.verify(null, hash, key, sig.subarray(10)))
      process.exit(1);
    console.log("ID da chave: " + Buffer.from(pub.subarray(2, 10)).reverse().toString("hex").toUpperCase());
  ' || die "a assinatura NÃO confere com a chave pública"
  echo "OK: a chave assina e a chave pública confere."
}

if [ "$1" = testar ]; then
  file=$(realpath -e -- "$2") || die "não achei o arquivo $2"
  [ -f "$dir/anchor-updater.key.pub" ] || die "falta $dir/anchor-updater.key.pub (guarde a pasta até este teste)"
  # A chave é uma linha só; o gerenciador costuma devolver com quebra de linha, e o assinador recusa.
  mkdir -m 700 "$tmp/restaurada"
  tr -d '[:space:]' < "$file" > "$tmp/restaurada/chave"
  check_key "$tmp/restaurada" chave "$dir/anchor-updater.key.pub"
  exit 0
fi

[ ! -e "$dir" ] || die "$dir já existe: nada é sobrescrito. Confira o que há nela antes de tirá-la."
read -r -p "Pasta do pendrive (ex.: /run/media/$USER/NOME): " usb
[ -d "$usb" ] || die "a pasta $usb não existe"
target="$usb/anchor-updater-key"
[ ! -e "$target" ] || die "$target já existe no pendrive: nada é sobrescrito"
if [ "$(stat -c %d "$usb")" = "$(stat -c %d "$HOME")" ]; then
  die "$usb está no mesmo disco da sua pasta pessoal: isso não é uma segunda cópia"
fi

mkdir -m 700 "$dir"
echo "Crie no gerenciador de senhas uma senha de 20 caracteres ou mais e cole-a quando for pedida."
docker run --rm -i "${tty[@]}" --network none --user "$(id -u):$(id -g)" -e HOME=/tmp \
  -v "$tmp/cli:/cli:ro" -v "$dir:/k" "$IMAGE" "$tauri" signer generate -w /k/anchor-updater.key \
  || die "a geração falhou"

mkdir "$target"
cp "$dir/anchor-updater.key" "$dir/anchor-updater.key.pub" "$target/"
sync
echo "Testando a cópia do PENDRIVE."
check_key "$target" anchor-updater.key "$dir/anchor-updater.key.pub"

cat <<EOF

Chave PÚBLICA (mande só este texto):
$(cat "$dir/anchor-updater.key.pub")

Falta, com você:
 1. Guardar no gerenciador de senhas o conteúdo de $dir/anchor-updater.key, a senha, a chave pública e a data.
 2. Salvar num arquivo o que o gerenciador devolve e rodar: bash .github/release/updater-key.sh testar ARQUIVO
 3. Apagar esse arquivo e a pasta $dir, e ejetar o pendrive.
EOF
