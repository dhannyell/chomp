//! The interface's language. Strings are written in English in the code and
//! looked up in the active language's table; a string a table lacks shows in
//! English. Numbers follow the language too ("1,204" / "1.204", "6.3" / "6,3").

use std::sync::atomic::{AtomicU8, Ordering};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Lang {
    En,
    Pt,
}

impl Lang {
    pub const ALL: [Lang; 2] = [Lang::En, Lang::Pt];

    /// The language's own name, for the picker.
    pub fn name(self) -> &'static str {
        match self {
            Lang::En => "English",
            Lang::Pt => "Português (Brasil)",
        }
    }

    pub fn code(self) -> &'static str {
        match self {
            Lang::En => "en",
            Lang::Pt => "pt-BR",
        }
    }

    pub fn from_code(s: &str) -> Option<Lang> {
        match s.to_ascii_lowercase().as_str() {
            "en" => Some(Lang::En),
            "pt" | "pt-br" => Some(Lang::Pt),
            _ => None,
        }
    }

    /// The system's interface language, when it is one of ours; else English.
    pub fn system() -> Lang {
        #[cfg(windows)]
        {
            #[link(name = "kernel32")]
            unsafe extern "system" {
                fn GetUserDefaultUILanguage() -> u16;
            }
            // The primary language is the low 10 bits; 0x16 is Portuguese.
            if unsafe { GetUserDefaultUILanguage() } & 0x3ff == 0x16 {
                return Lang::Pt;
            }
        }
        #[cfg(not(windows))]
        if std::env::var("LANG").is_ok_and(|l| l.starts_with("pt")) {
            return Lang::Pt;
        }
        Lang::En
    }
}

static LANG: AtomicU8 = AtomicU8::new(0);

pub fn lang() -> Lang {
    if LANG.load(Ordering::Relaxed) == 1 { Lang::Pt } else { Lang::En }
}

pub fn set_lang(l: Lang) {
    LANG.store(l as u8, Ordering::Relaxed);
}

fn lookup(en: &str) -> Option<&'static str> {
    lookup_in(lang(), en)
}

fn lookup_in(l: Lang, en: &str) -> Option<&'static str> {
    match l {
        Lang::En => None,
        Lang::Pt => PT.iter().find(|(k, _)| *k == en).map(|(_, v)| *v),
    }
}

/// `en` in the active language.
pub fn tr(en: &'static str) -> &'static str {
    lookup(en).unwrap_or(en)
}

/// `en` in the active language, with each `{}` replaced by the next argument.
pub fn trf(en: &'static str, args: &[&dyn std::fmt::Display]) -> String {
    let mut out = String::new();
    let mut args = args.iter();
    let mut rest = tr(en);
    while let Some(i) = rest.find("{}") {
        out.push_str(&rest[..i]);
        if let Some(a) = args.next() {
            out.push_str(&a.to_string());
        }
        rest = &rest[i + 2..];
    }
    out.push_str(rest);
    out
}

/// A label made at run time (a format's name, "resource · clip dictionary
/// v1"): each " · " part in the active language, versions and ids kept.
pub fn tr_label(s: &str) -> String {
    tr_label_in(lang(), s)
}

/// [`tr_label`] in language `l`.
pub fn tr_label_in(l: Lang, s: &str) -> String {
    if l == Lang::En {
        return s.to_string();
    }
    s.split(" · ")
        .map(|part| {
            // "clip dictionary v1" -> "clip dictionary" + " v1"; "resource 0x49" -> "resource" + " 0x49".
            let mut head = part;
            while let Some((h, t)) = head.rsplit_once(' ') {
                let version = t.len() > 1 && t.starts_with('v') && t[1..].chars().all(|c| c.is_ascii_digit());
                if !version && !t.starts_with("0x") {
                    break;
                }
                head = h;
            }
            format!("{}{}", lookup_in(l, head).unwrap_or(head), &part[head.len()..])
        })
        .collect::<Vec<_>>()
        .join(" · ")
}

/// 34402 -> "34,402" / "34.402".
pub fn group(n: usize) -> String {
    let sep = if lang() == Lang::Pt { '.' } else { ',' };
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(sep);
        }
        out.push(c);
    }
    out
}

/// `x` with `places` decimals: "6.3" / "6,3".
pub fn dec(x: f64, places: usize) -> String {
    let s = format!("{x:.places$}");
    if lang() == Lang::Pt { s.replace('.', ",") } else { s }
}

/// Brazilian Portuguese, by the English string.
static PT: &[(&str, &str)] = &[
    // Kinds and query words
    ("MODEL", "MODELO"),
    ("TEXTURE", "TEXTURA"),
    ("AUDIO", "ÁUDIO"),
    ("VIDEO", "VÍDEO"),
    ("DATA", "DADOS"),
    ("type:", "tipo:"),
    ("format:", "formato:"),
    ("texture", "textura"),
    ("model", "modelo"),
    ("audio", "áudio"),
    ("video", "vídeo"),
    ("data", "dados"),
    // Format names (chomp-vfs labels and their families)
    ("texture dictionary", "dicionário de texturas"),
    ("clip dictionary", "dicionário de clips"),
    ("localized text", "texto localizado"),
    ("resource", "recurso"),
    ("empty", "vazio"),
    ("RDS5 texture", "RDS5 textura"),
    ("PSO metadata", "metadados PSO"),
    ("text", "texto"),
    ("AWC audio", "áudio AWC"),
    ("binary XML", "XML binário"),
    ("binary", "binário"),
    // PSO sections
    ("instance data", "dados da instância"),
    ("structures (field layout)", "estruturas (layout dos campos)"),
    ("names", "nomes"),
    ("resources", "recursos"),
    ("size and checksum", "tamanho e checksum"),
    // Screens and actions
    ("Choose the game folder", "Escolher pasta do jogo"),
    ("All archives", "Todos os archives"),
    ("Load all", "Carregar tudo"),
    ("Binary XML (RBF0), converted", "XML binário (RBF0) convertido"),
    ("Binary XML (RBF0) unreadable: {}", "XML binário (RBF0) ilegível: {}"),
    ("Binary XML (RBF0): load all to convert", "XML binário (RBF0): carregue tudo para converter"),
    ("PSO metadata: the file's sections · fields by hash, see Hex", "Metadados PSO: seções do arquivo · campos por hash, veja Hex"),
    ("Text found in the binary", "Texto encontrado no binário"),
    ("Texture dictionary unreadable: {}", "Dicionário de texturas ilegível: {}"),
    ("PSO metadata (the RAGE parser's binary format)", "Metadados PSO (formato binário do parser do RAGE)"),
    ("Root structure: {}", "Estrutura raiz: {}"),
    ("Heightmap {}×{} · x {}…{} · y {}…{} · height {}…{} m", "Heightmap {}×{} · x {}…{} · y {}…{} · altura {}…{} m"),
    ("Text", "Texto"),
    ("DXGI format {} not supported yet", "formato DXGI {} ainda não suportado"),
    ("invalid size", "tamanho inválido"),
    ("Loading the whole file…", "Carregando o arquivo inteiro…"),
    ("audio: {}", "áudio: {}"),
    ("Extracting {}…", "Extraindo {}…"),
    ("Extracted · {} · {}", "Extraído · {} · {}"),
    ("Extract failed: {}", "Extrair falhou: {}"),
    ("Choose the output folder", "Escolher pasta de saída"),
    ("No mods yet", "Nenhum mod ainda"),
    ("Replace an asset in the Browser to make the first one.", "Substitua um asset no Navegador para criar o primeiro."),
    ("Game not connected", "Jogo não conectado"),
    ("The live bridge comes in a later phase.", "A ponte ao vivo chega numa fase seguinte."),
    ("Open {}: the viewer comes with the archive reader.", "Abrir {}: o visualizador chega com o leitor de archives."),
    ("Replace: the file picker comes with the mod project.", "Substituir: o seletor de arquivo chega com o projeto de mod."),
    ("Find in game: needs the live bridge.", "Achar no jogo: precisa da ponte ao vivo."),
    ("No installation", "Sem instalação"),
    ("Search assets, commands and mods", "Buscar assets, comandos e mods"),
    ("{} of {} entries · filter {} ms", "{} de {} entradas · filtro {} ms"),
    ("Reading the chosen folder's archives…", "Lendo os archives da pasta escolhida…"),
    ("{} indexed archives of {} · {} entries · read in {} ms", "{} archives com índice de {} · {} entradas · lido em {} ms"),
    ("No game folder chosen", "Nenhuma pasta do jogo escolhida"),
    ("Search", "Buscar"),
    ("Open", "Abrir"),
    ("Results", "Resultados"),
    ("Clear", "Limpar"),
    ("Replace", "Substituir"),
    ("Extract", "Extrair"),
    ("Find in game", "Achar no jogo"),
    ("Back", "Voltar"),
    ("Index · {} of {} archives readable · {} entries · {} plain indexes", "Índice · {} de {} archives legíveis · {} entradas · {} índices em claro"),
    ("Opening…", "Abrindo…"),
    ("Reading the chosen folder's archives", "Lendo os archives da pasta escolhida"),
    ("Index · reading", "Índice · lendo"),
    ("No folder chosen", "Nenhuma pasta escolhida"),
    ("Choose the folder with common.rpf and levels.rpf", "Escolha a pasta onde estão common.rpf e levels.rpf"),
    ("Index · empty", "Índice · vazio"),
    ("Game folder", "Pasta do jogo"),
    ("Change folder", "Trocar pasta"),
    ("Choose folder…", "Escolher pasta…"),
    ("no index", "sem índice"),
    ("Clear filters", "Limpar filtros"),
    ("error", "erro"),
    ("none", "nenhum"),
    ("Format", "Formato"),
    ("All formats", "Todos os formatos"),
    ("· {} results", "· {} resultados"),
    ("Name", "Nome"),
    ("Type", "Tipo"),
    ("Size", "Tamanho"),
    ("List", "Lista"),
    ("Grid", "Grade"),
    ("Modified", "Modificado"),
    ("Nothing found", "Nada encontrado"),
    ("Try another term or remove the type filter.", "Tente outro termo ou tire o filtro de tipo."),
    ("{} · {} in archive · offset {}", "{} · {} no archive · offset {}"),
    ("Revert", "Reverter"),
    ("Replace…", "Substituir…"),
    ("Extract…", "Extrair…"),
    ("View", "Visualizar"),
    ("Collapse", "Recolher"),
    ("Expand", "Expandir"),
    ("Opening video…", "Abrindo vídeo…"),
    ("Reading…", "Lendo…"),
    ("Showing the first {} of {}", "Mostrando os primeiros {} de {}"),
    ("No viewer for this format yet · see Hex", "Sem visualizador para este formato ainda · veja Hex"),
    ("Relations", "Relações"),
    ("Relations {}", "Relações {}"),
    ("Finding the relations between files… (only the first time is slow)", "Procurando relações entre os arquivos… (só a primeira vez demora)"),
    ("Relations unavailable", "Relações indisponíveis"),
    ("File relations: {} · {} s", "Relações entre arquivos: {} · {} s"),
    ("and {} more", "e mais {}"),
    ("Used by", "Usado em"),
    ("Uses", "Usa"),
    ("empty image", "imagem vazia"),
    ("PNG saved · {}", "PNG salvo · {}"),
    ("Save PNG failed: {}", "Salvar PNG falhou: {}"),
    ("Empty dictionary", "Dicionário vazio"),
    ("unnamed", "sem nome"),
    (" · {} layers (showing the 1st)", " · {} camadas (mostrando a 1ª)"),
    ("Decoding…", "Decodificando…"),
    ("Save PNG…", "Salvar PNG…"),
    ("Click a byte to see what it stands for.", "Clique num byte para ver o que ele representa."),
    ("None", "Nenhuma"),
    ("Settings", "Configurações"),
    ("Chomp only reads the chosen folder. Plain indexes of signed archives can go in %LOCALAPPDATA%\\chomp\\toc.", "O Chomp só lê a pasta escolhida. Índices em claro de archives assinados podem ser postos em %LOCALAPPDATA%\\chomp\\toc."),
    ("Language", "Idioma"),
    ("The interface's language. Names and file contents stay as the game has them.", "O idioma da interface. Nomes e conteúdo dos arquivos ficam como o jogo os tem."),
    ("When extracting", "Ao extrair"),
    ("Each file asks where to save, starting in the output folder.", "Cada arquivo pergunta onde salvar, começando na pasta de saída."),
    ("Files go to the output folder, in folders named after the archive's path.", "Os arquivos vão para a pasta de saída, em pastas com o caminho do archive."),
    ("Ask where to save", "Perguntar onde salvar"),
    ("Use the output folder", "Usar a pasta de saída"),
    ("Output folder", "Pasta de saída"),
    ("Replay", "Repetir"),
    ("Pause", "Pausar"),
    ("Play", "Reproduzir"),
    ("Space", "Espaço"),
    ("Exit full screen", "Sair da tela cheia"),
    ("Full screen", "Tela cheia"),
    ("{}×{} · {} fps · {} frames · {}", "{}×{} · {} fps · {} quadros · {}"),
    ("audio {} Hz, {} channels", "áudio {} Hz, {} canais"),
    ("no audio", "sem áudio"),
    ("Opening sound bank…", "Abrindo banco de som…"),
    ("stereo", "estéreo"),
    ("Previous", "Anterior"),
    ("Next", "Próximo"),
    ("sound {} of {} · id {} · {}", "som {} de {} · id {} · {}"),
    ("no audio output", "sem saída de áudio"),
    ("sound bank too big to open ({} MB)", "banco de som grande demais para abrir ({} MB)"),
    ("bank without sounds ({} streams)", "banco sem sons ({} streams)"),
    ("no packets", "sem pacotes"),
    ("{} is not decoded yet", "{} ainda não é decodificado"),
    ("audio format {} not supported", "formato de áudio {} não suportado"),
];

#[cfg(test)]
mod tests {
    use super::*;

    /// Every `tr("…")`/`trf("…")` in the sources has a Portuguese entry, and
    /// the table has no key twice.
    #[test]
    fn table_covers_the_sources() {
        let srcs = [
            include_str!("app.rs"),
            include_str!("theme.rs"),
            include_str!("player.rs"),
            include_str!("sound.rs"),
            include_str!("data.rs"),
            include_str!("ui/mod.rs"),
        ];
        let mut missing = Vec::new();
        for src in srcs {
            for call in ["tr(\"", "trf(\""] {
                let mut rest = src;
                while let Some(i) = rest.find(call) {
                    rest = &rest[i + call.len()..];
                    let end = rest.find("\"").unwrap();
                    // Undo the source's escapes.
                    let key = rest[..end].replace("\\\\", "\\");
                    if !PT.iter().any(|(k, _)| *k == key) && !missing.contains(&key) {
                        missing.push(key);
                    }
                }
            }
        }
        assert!(missing.is_empty(), "no Portuguese for: {missing:#?}");
        for (i, (k, _)) in PT.iter().enumerate() {
            assert!(!PT[..i].iter().any(|(j, _)| j == k), "twice: {k}");
        }
    }

    #[test]
    fn formats() {
        set_lang(Lang::Pt);
        assert_eq!(group(34402), "34.402");
        assert_eq!(dec(6.25, 1), "6,2");
        assert_eq!(trf("{} of {} entries · filter {} ms", &[&1, &"2", &dec(0.5, 1)]), "1 de 2 entradas · filtro 0,5 ms");
        assert_eq!(tr_label("zlib · resource · clip dictionary v1"), "zlib · recurso · dicionário de clips v1");
        assert_eq!(tr_label("resource 0x49 v3"), "recurso 0x49 v3");
        set_lang(Lang::En);
        assert_eq!(group(34402), "34,402");
        assert_eq!(tr_label("resource 0x49"), "resource 0x49");
    }
}
