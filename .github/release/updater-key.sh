#!/usr/bin/env bash
# Gera e confere a chave do updater NO PC DO DONO (project/RELEASE.md, "Trocar a chave do updater").
#   bash .github/release/updater-key.sh gerar
#   bash .github/release/updater-key.sh testar ARQUIVO_DA_CHAVE [ARQUIVO_DA_PUBLICA]
# Precisa de Docker. A chave nunca entra num contêiner com rede.
set -euo pipefail

IMAGE=node@sha256:2cf067cfed83d5ea958367df9f966191a942351a2df77d6f0193e162b5febfc0
here=$(cd "$(dirname "$0")" && pwd)
dir="${UPDATER_KEY_DIR:-$HOME/anchor-updater-key}"

die() { echo "ERRO: $*" >&2; exit 1; }

usage() { die "uso: updater-key.sh gerar | testar ARQUIVO_DA_CHAVE [ARQUIVO_DA_PUBLICA]"; }
case "${1:-}" in
  gerar) [ $# = 1 ] || usage ;;
  testar) [ $# = 2 ] || [ $# = 3 ] || usage ;;
  *) usage ;;
esac
[ "$(id -u)" != 0 ] || die "não use sudo: a chave iria para a pasta do root"
command -v docker > /dev/null || die "falta o Docker"
docker info > /dev/null 2>&1 || die "o Docker não responde: ligue o serviço (systemctl start docker) e confira se seu usuário está no grupo docker"

if [ "$1" = testar ]; then
  file=$(realpath -e -- "$2") || die "não achei o arquivo $2"
  pubfile=${3:-}
  if [ -z "$pubfile" ]; then
    if [ -f "$file.pub" ]; then pubfile="$file.pub"; else pubfile="$dir/anchor-updater.key.pub"; fi
  fi
  [ -f "$pubfile" ] || die "não achei a chave pública: passe o arquivo .pub como 3º argumento"
else
  [ ! -e "$dir" ] || die "$dir já existe: há uma chave gerada antes. Teste-a com: bash \"$0\" testar \"$dir/anchor-updater.key\""
  read -r -p "Pasta onde o pendrive está montado (ex.: /run/media/$USER/NOME): " usb
  mountpoint -q -- "$usb" || die "$usb não é a raiz de um pendrive montado (confira com: lsblk -o NAME,SIZE,MOUNTPOINT; para montar: udisksctl mount -b /dev/sdX1)"
  case "$(findmnt -no FSTYPE --target "$usb")" in
    tmpfs | ramfs | overlay) die "$usb fica na memória: não é um pendrive" ;;
  esac
  [ "$(stat -c %d -- "$usb")" != "$(stat -c %d -- "$HOME")" ] || die "$usb está no mesmo disco da sua pasta pessoal"
  target="$usb/anchor-updater-key"
  [ ! -e "$target" ] || die "$target já existe no pendrive: nada é sobrescrito. Se é de uma troca anterior, renomeie a pasta e rode de novo"
  # Antes de gerar qualquer coisa: o pendrive aceita escrita?
  probe="$usb/.anchor-escrita-$$"
  { : > "$probe" && rm -- "$probe"; } 2> /dev/null || die "não consigo escrever em $usb (só leitura, sem permissão ou cheio)"
fi

# Tudo nasce aqui e só vai para o lugar depois de testado: um erro no meio não deixa sobra.
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
mkdir "$tmp/cli" "$tmp/work" "$tmp/key"
cp "$here/../../desktop/package.json" "$here/../../desktop/package-lock.json" "$tmp/cli/"
cp "$here/bridge-proof.txt" "$tmp/work/prova"

echo "Baixando o assinador do Tauri (versão do package-lock.json). Pode levar alguns minutos..."
docker run --rm --user "$(id -u):$(id -g)" -e HOME=/tmp -v "$tmp/cli:/cli" -w /cli "$IMAGE" \
  npm ci --ignore-scripts --legacy-peer-deps --no-audit --no-fund > "$tmp/npm.log" 2>&1 \
  || { tail -20 "$tmp/npm.log" >&2; die "não consegui baixar o assinador (veja o erro acima)"; }

# Contêiner sem rede e sem log do Docker; `$1` é a pasta montada em /k, o resto é o comando.
offline() {
  local keys=$1 term=()
  shift
  # Com a entrada fora do terminal, `docker run -t` falha antes de rodar o comando.
  if [ -t 0 ]; then term=(-t); fi
  docker run --rm -i "${term[@]}" --log-driver none --network none --user "$(id -u):$(id -g)" -e HOME=/tmp \
    -v "$tmp/cli:/cli:ro" -v "$keys:/k" -v "$tmp/work:/work" -w /work "$IMAGE" "$@"
}
tauri=/cli/node_modules/.bin/tauri

# Assina a prova com a chave `$1/$2`, confere com a pública `$3` e deixa a assinatura em work/prova.sig.
check_key() {
  local keys=$1 name=$2 pub=$3
  rm -f "$tmp/work/prova.sig"
  if offline "$keys" "$tauri" signer sign -f "/k/$name" -p '' prova < /dev/null > /dev/null 2>&1; then
    die "a chave não tem senha: rode de novo e digite uma senha"
  fi
  rm -f "$tmp/work/prova.sig"
  local try
  for try in 1 2 3; do
    echo "Senha da chave: espere aparecer 'Password:' e só então cole."
    if offline "$keys" "$tauri" signer sign -f "/k/$name" prova; then break; fi
    [ "$try" != 3 ] || die "não assinou em 3 tentativas (senha errada ou arquivo danificado)"
  done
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

# O que o assistente precisa: os dois são públicos.
public_block() {
  echo "PUBKEY $(tr -d '[:space:]' < "$1")"
  echo "PROVA $(tr -d '[:space:]' < "$tmp/work/prova.sig")"
}

if [ "$1" = testar ]; then
  # A chave é uma linha só; o gerenciador costuma devolver com quebra de linha, e o assinador recusa.
  tr -d '[:space:]' < "$file" > "$tmp/key/chave"
  check_key "$tmp/key" chave "$pubfile"
  printf '\nAs duas linhas públicas (mande ao assistente só elas, no fim do passo 4 do roteiro):\n'
  public_block "$pubfile"
  exit 0
fi

echo "Crie no gerenciador de senhas uma senha de 20 caracteres ou mais. Cole só quando aparecer 'Password:'."
offline "$tmp/key" "$tauri" signer generate -w /k/anchor-updater.key || die "a geração falhou; nada foi gravado, rode de novo"
check_key "$tmp/key" anchor-updater.key "$tmp/key/anchor-updater.key.pub"
public_block "$tmp/key/anchor-updater.key.pub" > "$tmp/key/publico.txt"

mkdir -m 700 "$dir"
cp "$tmp/key/"* "$dir/"
mkdir "$target" && cp "$tmp/key/"* "$target/" \
  || die "a cópia no pendrive falhou. A chave está em $dir: copie a pasta à mão para o pendrive"
# `sync` com os arquivos devolve o erro de escrita; sem argumento, não.
sync "$target"/* || die "o pendrive não confirmou a gravação. A chave está em $dir: copie a pasta à mão para outro pendrive"
for f in "$tmp/key/"*; do cmp "$f" "$target/${f##*/}" || die "a cópia no pendrive saiu diferente"; done

cat <<EOF

Pronto. Estas duas linhas são públicas (também em $dir/publico.txt); são a única coisa que vai ao assistente, no fim:
$(cat "$dir/publico.txt")

Falta, com você, nesta ordem:
 1. No gerenciador de senhas: o conteúdo de $dir/anchor-updater.key, a senha e o conteúdo de anchor-updater.key.pub e de publico.txt.
 2. Ejetar o pendrive, conectar de novo e rodar:
    bash "$0" testar "$target/anchor-updater.key"
 3. Salvar num arquivo o que o gerenciador devolve e rodar: bash "$0" testar ARQUIVO
 4. Só depois dos dois testes: gravar os segredos novos (passo 4 do roteiro, em project/RELEASE.md),
    mandar as duas linhas ao assistente, apagar esse arquivo e a pasta $dir, e ejetar o pendrive.
EOF
