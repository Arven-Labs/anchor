#!/usr/bin/env bash
# Sobe um Garage descartável e o `arca-gateway` sobre ele, e roda os testes `gateway_tests` do app.
# Uso (só no CI): testar.sh <binário do arca-gateway>
# Todas as chaves nascem aqui e morrem com o job. O log do CI é público: não imprima os valores.
set -euo pipefail

GATEWAY=$(realpath "${1:?uso: testar.sh <binário do arca-gateway>}")
HERE=$(cd "$(dirname "$0")" && pwd)
# O mesmo Garage do ensaio do arven (`deploy/testar.sh`).
GARAGE_IMAGE='dxflrs/garage:v2.5.0@sha256:677e5b758e4425a325b811c425c026bf35a4bf42f7ddbaa773de3f4fd779a5a5'
GARAGE=anchor-gateway-garage
WORK=$(mktemp -d)
gateway_pid=

finish() {
    local status=$?
    if [ "$status" != 0 ] && [ -f "$WORK/gateway.log" ]; then
        echo "--- log do gateway (fim) ---"
        tail -n 60 "$WORK/gateway.log"
    fi
    [ -z "$gateway_pid" ] || kill "$gateway_pid" 2>/dev/null || true
    docker rm -f "$GARAGE" >/dev/null 2>&1 || true
    rm -rf "$WORK"
}
trap finish EXIT

cat >"$WORK/garage.toml" <<EOF
metadata_dir = "/var/lib/garage/meta"
data_dir = "/var/lib/garage/data"
db_engine = "sqlite"
replication_factor = 1
rpc_bind_addr = "127.0.0.1:3901"
rpc_public_addr = "127.0.0.1:3901"
rpc_secret = "$(openssl rand -hex 32)"

[s3_api]
s3_region = "garage"
api_bind_addr = "0.0.0.0:3900"
root_domain = ".s3.garage.localhost"
EOF
chmod 0444 "$WORK/garage.toml"
docker run -d --name "$GARAGE" -p 127.0.0.1:3900:3900 -v "$WORK/garage.toml:/etc/garage.toml:ro" \
    "$GARAGE_IMAGE" >/dev/null
for _ in $(seq 30); do
    docker exec "$GARAGE" /garage status >/dev/null 2>&1 && break
    sleep 1
done
node=$(docker exec "$GARAGE" /garage status | awk '/^[0-9a-f]{16}/ && !seen {print $1; seen=1}')
[ -n "$node" ] || { echo "o Garage não ficou pronto"; exit 1; }
docker exec "$GARAGE" /garage layout assign -z dc1 -c 2G "$node" >/dev/null
docker exec "$GARAGE" /garage layout apply --version 1 >/dev/null
docker exec "$GARAGE" /garage bucket create backup >/dev/null
docker exec "$GARAGE" /garage key create gateway >"$WORK/key"
docker exec "$GARAGE" /garage bucket allow --read --write --owner backup --key gateway >/dev/null

# A chave que assina os tokens do ensaio; o gateway só recebe a pública.
openssl genpkey -algorithm ed25519 -out "$WORK/chave.pem" 2>/dev/null
public=$(openssl pkey -in "$WORK/chave.pem" -pubout -outform DER | tail -c 32 | basenc --base64url -w0 | tr -d '=')

# `kid`, `iss` e `aud` repetem as constantes de `gateway_tests.rs`.
ARCA_GATEWAY_LISTEN=127.0.0.1:8787 \
    ARCA_GATEWAY_LEDGER_PATH="$WORK/ledger.db" \
    ARCA_GATEWAY_TOKEN_ISS=https://emissor.ensaio.invalid \
    ARCA_GATEWAY_TOKEN_AUD=arca-backup-ensaio \
    ARCA_GATEWAY_TOKEN_KEYS="[{\"kid\":\"ensaio-1\",\"key\":\"$public\"}]" \
    ARCA_GATEWAY_S3_ENDPOINT=http://127.0.0.1:3900 \
    ARCA_GATEWAY_S3_REGION=garage \
    ARCA_GATEWAY_S3_BUCKET=backup \
    ARCA_GATEWAY_S3_ACCESS_KEY_ID="$(awk '/^Key ID:/ {print $3}' "$WORK/key")" \
    ARCA_GATEWAY_S3_SECRET_ACCESS_KEY="$(awk '/^Secret key:/ {print $3}' "$WORK/key")" \
    ARCA_GATEWAY_S3_ALLOW_HTTP=true \
    "$GATEWAY" >"$WORK/gateway.log" 2>&1 &
gateway_pid=$!
for _ in $(seq 30); do
    grep -q 'listening on' "$WORK/gateway.log" && break
    kill -0 "$gateway_pid" 2>/dev/null || { echo "o gateway não subiu"; exit 1; }
    sleep 1
done
grep -q 'listening on' "$WORK/gateway.log" || { echo "o gateway não ficou pronto"; exit 1; }

cd "$HERE/../../desktop/src-tauri"
# Um de cada vez: o gateway limita por conta e por IP, e os tempos medidos não se misturam.
ANCHOR_GATEWAY_URL=http://127.0.0.1:8787 ANCHOR_GATEWAY_KEY="$WORK/chave.pem" \
    cargo test --locked --lib gateway_tests -- --ignored --test-threads=1 --nocapture | tee "$WORK/testes.log"
# Um filtro que não casa com nada passa sem rodar teste algum.
grep -q 'test result: ok. 8 passed' "$WORK/testes.log" || { echo "esperava 8 testes aprovados"; exit 1; }
