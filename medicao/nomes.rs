// MEDIÇÃO DESCARTÁVEL (P42, Sessão 470). NÃO MESCLAR. Só `std`, compilado com `rustc`.
// Pergunta: como o sistema de arquivos do runner trata os nomes que um backup feito em
// outro sistema pode trazer? Imprime só texto fixo e resultados; nenhum dado pessoal.
use std::fs;
use std::path::Path;

fn describe<T: std::fmt::Debug>(result: &std::io::Result<T>) -> String {
    match result {
        Ok(value) => format!("ok({value:?})"),
        Err(error) => format!("ERR(kind={:?}, os={:?})", error.kind(), error.raw_os_error()),
    }
}

// Escreve `name` dentro de `base`, lê de volta pelo mesmo caminho e pede o tamanho.
fn probe(base: &Path, label: &str, name: &str) -> bool {
    let path = base.join(name);
    let write = fs::write(&path, b"conteudo");
    let read = fs::read(&path).map(|bytes| bytes.len());
    let meta = fs::metadata(&path).map(|meta| meta.len());
    println!(
        "CASE {label:<30} utf8={:<4} utf16={:<4} name={name:?}\n     write={} read={} meta={}",
        name.len(),
        name.encode_utf16().count(),
        describe(&write),
        describe(&read),
        describe(&meta)
    );
    write.is_ok()
}

fn list(base: &Path, title: &str) {
    println!("LIST {title}");
    let mut rows: Vec<String> = match fs::read_dir(base) {
        Ok(entries) => entries
            .filter_map(Result::ok)
            .map(|entry| {
                let len = entry.metadata().map(|meta| meta.len()).unwrap_or(u64::MAX);
                format!("  {:?} len={len}", entry.file_name())
            })
            .collect(),
        Err(error) => vec![format!("  read_dir falhou: {error}")],
    };
    rows.sort();
    for row in rows {
        println!("{row}");
    }
}

fn main() {
    let base = std::env::temp_dir().join(format!("anchor_medicao_{}", std::process::id()));
    fs::create_dir_all(&base).expect("criar a pasta de medição");
    println!("os={} arch={} dir={}", std::env::consts::OS, std::env::consts::ARCH, base.display());

    // Controle: tem de funcionar em qualquer sistema, senão a rodada não mediu nada.
    let control_ok = probe(&base, "controle", "1700_ab_normal.pdf");

    let mut measured = 0;
    let named: Vec<(&str, String)> = vec![
        ("dois-pontos (stream no NTFS)", "1700_ab_Relatório: 2024.pdf".to_owned()),
        ("dois-pontos simples", "1700_ab_a:b".to_owned()),
        ("interrogação", "1700_ab_Qual é?.pdf".to_owned()),
        ("menor que", "1700_ab_a<b".to_owned()),
        ("pipe", "1700_ab_a|b".to_owned()),
        ("aspas", "1700_ab_a\"b".to_owned()),
        ("asterisco", "1700_ab_a*b".to_owned()),
        ("controle 0x01", "1700_ab_c\u{1}d".to_owned()),
        ("ponto no fim", "1700_ab_x.".to_owned()),
        ("espaço no fim", "1700_ab_x ".to_owned()),
        ("reservado CON", "CON".to_owned()),
        ("reservado con.txt", "con.txt".to_owned()),
        ("reservado NUL", "NUL".to_owned()),
        ("reservado COM1", "COM1".to_owned()),
        ("CON dentro de um nome (controle)", "1700_ab_CON".to_owned()),
        ("255 x (bytes e UTF-16 = 255)", "x".repeat(255)),
        ("256 x (256)", "x".repeat(256)),
        ("127 ã (254 bytes, 127 UTF-16)", "ã".repeat(127)),
        ("128 ã (256 bytes, 128 UTF-16)", "ã".repeat(128)),
        ("255 ã (510 bytes, 255 UTF-16)", "ã".repeat(255)),
    ];
    for (label, name) in &named {
        probe(&base, label, name);
        measured += 1;
    }

    // Par que o Windows pode colapsar: `x.` e `x` são o mesmo arquivo?
    let dotted = fs::write(base.join("1700_ab_par."), b"AAAA");
    let plain = fs::write(base.join("1700_ab_par"), b"BB");
    let read_dotted = fs::read(base.join("1700_ab_par.")).map(|b| b.len());
    let read_plain = fs::read(base.join("1700_ab_par")).map(|b| b.len());
    println!(
        "PAIR par. e par: write(par.)={} write(par)={} read(par.)={} read(par)={}",
        describe(&dotted),
        describe(&plain),
        describe(&read_dotted),
        describe(&read_plain)
    );
    measured += 1;

    // Caminho acima de 260 caracteres.
    let mut deep = base.clone();
    for _ in 0..8 {
        deep.push("d".repeat(40));
    }
    let made = fs::create_dir_all(&deep);
    let wrote = fs::write(deep.join("f.txt"), b"conteudo");
    println!(
        "DEEP path_len={} create_dir_all={} write={}",
        deep.to_string_lossy().chars().count(),
        describe(&made),
        describe(&wrote)
    );
    measured += 1;

    list(&base, "pasta de medição (só o nível de cima)");
    let listed_control = fs::read_dir(&base)
        .map(|entries| entries.filter_map(Result::ok).any(|e| e.file_name() == "1700_ab_normal.pdf"))
        .unwrap_or(false);

    fs::remove_dir_all(&base).ok();
    println!("casos medidos: {measured} de {} (+ controle ok={control_ok}, listado={listed_control})", named.len() + 2);
    if !(control_ok && listed_control) {
        eprintln!("A MEDIÇÃO NÃO VALE: o controle não foi gravado e listado");
        std::process::exit(1);
    }
}
