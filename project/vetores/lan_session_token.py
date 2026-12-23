#!/usr/bin/env python3
"""Vetor do código da URL na rede local (P47), por uma implementação independente (só stdlib).

    python3 -I project/vetores/lan_session_token.py

Imprime o código de cada `sessionId` abaixo. Os três valores estão fixados nos testes de
`desktop/src-tauri/src/lan_sweep.rs`; o CI não roda este script. Os dois primeiros são os mesmos
de `project/vetores/lan_session_token.py` do TruthID, o outro lado do protocolo (o segundo prova
o zero à esquerda no hex).
HKDF-SHA256 (RFC 5869): IKM = bytes UTF-8 do `sessionId`, salt "TruthID LAN", info "path-v1",
16 bytes, em hex minúsculo.
"""

import hashlib
import hmac


def lan_session_token(session_id: str) -> str:
    prk = hmac.new(b"TruthID LAN", session_id.encode("utf-8"), hashlib.sha256).digest()
    return hmac.new(prk, b"path-v1\x01", hashlib.sha256).digest()[:16].hex()


for session_id in ("000102030405060708090a0b0c0d0e0f", "abc123", "session-abc"):
    print(f"{session_id} -> {lan_session_token(session_id)}")
