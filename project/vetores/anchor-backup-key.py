#!/usr/bin/env python3
"""Vetores do teste 1 de `backup_arca/key.rs` (ADR 0012, decisão 2).

Calcula HKDF-SHA256 (RFC 5869) só com a biblioteca padrão, sem a crate `hkdf` do anchor, para
que o teste Rust compare contra uma segunda implementação:

    chave de backup = HKDF-SHA256(ikm = K, salt = nenhum (32 zeros), info = b"anchor/backup/v1")

Como rodar (o CI NÃO o roda): `python3 project/vetores/anchor-backup-key.py`.
Saída esperada (copiada para `key_tests.rs`; se mudar, o formato do backup mudou):

    K    = 0707070707070707070707070707070707070707070707070707070707070707
    out  = e19030a710d3cda99ba66d22e96edb18072525d060daad78449d4e7768023324
    K    = 0000000000000000000000000000000000000000000000000000000000000000
    out  = 894ae2818058e007f6a50216963c865a387fd100d403ea89b2dd7d0004bb2a99
"""

import hashlib
import hmac

INFO = b"anchor/backup/v1"


def hkdf_sha256(ikm: bytes, info: bytes, length: int = 32) -> bytes:
    # extract: sem salt, o RFC 5869 §2.2 usa HashLen zeros
    prk = hmac.new(b"\x00" * 32, ikm, hashlib.sha256).digest()
    # expand: um bloco basta para 32 bytes
    assert length <= 32
    return hmac.new(prk, info + b"\x01", hashlib.sha256).digest()[:length]


if __name__ == "__main__":
    for root in (bytes([7]) * 32, bytes(32)):
        print("K    =", root.hex())
        print("out  =", hkdf_sha256(root, INFO).hex())
