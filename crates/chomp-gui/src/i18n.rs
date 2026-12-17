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

/// An error message from chomp-vfs in the active language: its English
/// template is found in [`ERRORS`] and the parts that vary are kept.
pub fn tr_error(s: &str) -> String {
    if lang() == Lang::En {
        return s.to_string();
    }
    // Longer templates first, so "block +{}: zlib stream does not end" wins over "block +{}: {}".
    let mut by_len: Vec<&(&str, &str)> = ERRORS.iter().collect();
    by_len.sort_by_key(|(en, _)| std::cmp::Reverse(en.len()));
    for (en, pt) in by_len {
        if let Some(args) = matches(en, s) {
            let mut out = String::new();
            let mut args = args.into_iter();
            let mut rest = *pt;
            while let Some(i) = rest.find("{}") {
                out.push_str(&rest[..i]);
                out.push_str(args.next().unwrap_or_default());
                rest = &rest[i + 2..];
            }
            out.push_str(rest);
            return out;
        }
    }
    s.to_string()
}

/// The parts of `s` that fill `template`'s `{}`s, when `s` follows it.
fn matches<'a>(template: &str, s: &'a str) -> Option<Vec<&'a str>> {
    let pieces: Vec<&str> = template.split("{}").collect();
    let mut rest = s.strip_prefix(pieces[0])?;
    let mut args = Vec::new();
    for (k, piece) in pieces.iter().enumerate().skip(1) {
        let at = if k == pieces.len() - 1 {
            if !rest.ends_with(piece) {
                return None;
            }
            rest.len() - piece.len()
        } else {
            rest.find(piece)?
        };
        args.push(&rest[..at]);
        rest = &rest[at + piece.len()..];
    }
    (pieces.len() > 1 || rest.is_empty()).then_some(args)
}

/// chomp-vfs's error messages, `{}` where they vary.
static ERRORS: &[(&str, &str)] = &[
    ("BVH: no data block", "BVH: sem bloco de dados"),
    ("BVH: unknown layout", "BVH: estrutura desconhecida"),
    ("BVH: data ends early", "BVH: os dados terminam antes do esperado"),
    ("BVH: bad leaf count", "BVH: número de folhas inválido"),
    ("BVH: bad tree table", "BVH: tabela da árvore inválida"),
    ("BVH: bad level count", "BVH: número de níveis inválido"),
    ("BVH: bad tree section", "BVH: seção da árvore inválida"),
    ("BVH: bad child count", "BVH: número de filhos inválido"),
    ("BVH: leaf lists end early", "BVH: as listas de folhas terminam antes do esperado"),
    ("BVH: bad leaf list", "BVH: lista de folhas inválida"),
    ("BVH: its triangles do not match the model's", "BVH: os triângulos não correspondem aos do modelo"),
    ("BVH: broken tree", "BVH: árvore corrompida"),
    ("The animation does not match the selected skeleton", "A animação não é compatível com o esqueleto selecionado"),
    ("Resource is too large for animation preview", "O recurso é grande demais para a prévia de animação"),
    ("Selected asset no longer exists", "O recurso selecionado não está mais disponível"),
    ("Selected skeleton does not contain a supported skeleton", "O recurso selecionado não contém um esqueleto compatível"),
    ("No animations found in the selected dictionary", "Nenhuma animação foi encontrada no dicionário selecionado"),
    ("Selected model contains no supported drawable", "O modelo selecionado não contém uma malha compatível"),
    ("Selected model has no supported skin weights", "O modelo selecionado não contém pesos de esqueleto compatíveis"),
    ("The model geometry layout is inconsistent", "A estrutura das geometrias do modelo é inconsistente"),
    ("Invalid geometry indices", "Os índices da geometria são inválidos"),
    ("Geometry vertices are not independent", "As geometrias compartilham vértices de uma forma ainda não suportada"),
    ("Vertex references a missing bone", "Um vértice faz referência a um osso ausente"),
    ("The selected model and skeleton do not have matching bones", "O modelo e o esqueleto selecionados não possuem ossos compatíveis"),
    ("The model vertex ranges are incomplete", "As faixas de vértices do modelo estão incompletas"),
    ("unsupported channel type {}", "Tipo de canal ainda não suportado: {}"),
    ("fragment without a drawable", "fragmento sem drawable"),
    ("drawable without supported models", "drawable sem modelos compatíveis"),
    ("invalid texture chunk length", "tamanho inválido do bloco de textura"),
    ("texture chunk exceeds the size limit", "bloco de textura acima do limite de tamanho"),
    ("invalid BCPack chunk length", "tamanho inválido do bloco BCPack"),
    ("only zlib texture chunks support replacement", "só é possível substituir blocos de textura em zlib"),
    ("drawable without models", "drawable sem modelos"),
    ("invalid model", "modelo inválido"),
    ("geometry without a vertex buffer", "geometria sem buffer de vértices"),
    ("geometry without an index buffer", "geometria sem buffer de índices"),
    ("vertex data outside the physical part", "dados de vértices fora da parte física"),
    ("index data outside the physical part", "dados de índices fora da parte física"),
    ("geometry without positions", "geometria sem posições"),
    ("invalid vertex data", "dados de vértices inválidos"),
    ("truncated vertex data", "dados de vértices truncados"),
    ("invalid vertex buffer", "buffer de vértices inválido"),
    ("write past the resource", "escrita além do recurso"),
    ("vertex attributes of different lengths", "atributos de vértice de tamanhos diferentes"),
    ("too many triangles", "triângulos demais"),
    ("triangle vertex {} out of range", "vértice de triângulo {} fora do intervalo"),
    ("{} vertices, room for {}", "{} vértices, cabem {}"),
    ("bone number past the geometry's {}", "número de osso além dos {} da geometria"),
    ("index data {} bytes, room for {}", "dados de índices com {} bytes, cabem {}"),
    ("truncated .glb", ".glb truncado"),
    ("no JSON chunk", "sem bloco JSON"),
    ("bad accessor", "accessor inválido"),
    ("accessor without count", "accessor sem count"),
    ("accessor without componentType", "accessor sem componentType"),
    ("bad buffer view", "buffer view inválida"),
    ("accessor past the buffer", "accessor além do buffer"),
    ("bad mesh", "malha inválida"),
    ("primitive without attributes", "primitiva sem atributos"),
    ("primitive without positions", "primitiva sem posições"),
    ("JSON: unterminated string", "JSON: string não terminada"),
    ("JSON: bad escape", "JSON: escape inválido"),
    ("not a .glb file (only binary glTF is read)", "não é um arquivo .glb (só glTF binário é lido)"),
    ("external buffers are not read: export as .glb", "buffers externos não são lidos: exporte como .glb"),
    ("index past the vertices", "índice além dos vértices"),
    ("JSON: too deep", "JSON: aninhamento demais"),
    ("accessor type {} not read", "tipo de accessor {} não lido"),
    ("component type {} not read", "tipo de componente {} não lido"),
    ("JSON: trailing data at {}", "JSON: dados sobrando em {}"),
    ("the entry is not zlib streams", "a entrada não é feita de fluxos zlib"),
    ("the resource changed size", "o recurso mudou de tamanho"),
    ("position axis order {} not supported yet", "ordem de eixos {} das posições ainda não suportada"),
    ("position format {} not supported yet", "formato de posição {} ainda não suportado"),
    ("invalid meshlets", "meshlets inválidos"),
    ("not a texture store", "não é um arquivo de texturas"),
    ("invalid texture store", "arquivo de texturas inválido"),
    ("truncated texture store", "arquivo de texturas truncado"),
    ("texture outside the store", "textura fora do arquivo"),
    ("corrupt texture chunk", "bloco de texturas corrompido"),
    ("texture compressed with BCPack, not supported yet", "textura comprimida com BCPack, ainda não suportada"),
    ("the new texture does not fit in the store; try a simpler picture", "a nova textura não cabe no arquivo; tente uma imagem mais simples"),
    ("unknown texture format", "formato de textura desconhecido"),
    ("no such texture", "textura não encontrada"),
    ("cannot encode {} yet", "ainda não é possível codificar {}"),
    ("picture size does not match the texture", "o tamanho da imagem não corresponde ao da textura"),
    ("unexpected end at {}", "fim inesperado em {}"),
    ("not AWC", "não é AWC"),
    ("invalid stream count", "contagem de streams inválida"),
    ("chunk {} outside the file", "chunk {} fora do arquivo"),
    ("invalid multichannel format", "formato multicanal inválido"),
    ("pages past the block", "páginas além do bloco"),
    ("{} is not a folder", "{} não é uma pasta"),
    ("{} has no common.rpf and levels.rpf", "{} não tem common.rpf e levels.rpf"),
    ("not RPF9", "não é RPF9"),
    ("payload past the end of the file", "payload além do fim do arquivo"),
    ("end at +{}: {} bytes expanded, {} expected", "fim em +{}: {} bytes expandidos, {} esperados"),
    ("block +{}: zlib stream does not end", "bloco +{}: fluxo zlib não termina"),
    ("block +{}: {} bytes expanded", "bloco +{}: {} bytes expandidos"),
    ("block +{}: {}", "bloco +{}: {}"),
    ("literal block at the start", "bloco literal no início"),
    ("{} bytes expanded, {} expected", "{} bytes expandidos, {} esperados"),
    ("no zlib stream", "nenhum fluxo zlib"),
    ("not PAMH", "não é PAMH"),
    ("PAMH {}×{} truncated", "PAMH {}×{} cortado"),
    ("unknown name {} at {}", "nome {} desconhecido em {}"),
    ("value type {} at {}", "tipo de valor {} em {}"),
    ("not RBF0", "não é RBF0"),
    ("closing tag without an element at {}", "fechamento sem elemento em {}"),
    ("{} elements not closed", "{} elementos sem fechamento"),
    ("empty document", "documento vazio"),
    ("missing RPF9 header", "cabeçalho RPF9 ausente"),
    ("unknown index layout", "layout de índice desconhecido"),
    ("directory out of bounds", "diretório fora dos limites"),
    ("invalid descriptor", "descritor inválido"),
    ("invalid payload descriptor stride", "tamanho de registro inválido no descritor de dados"),
    ("unsupported RPF9 chunk format {}", "formato de bloco RPF9 {} incompatível"),
    ("invalid RPF9 chunk padding", "preenchimento inválido no bloco RPF9"),
    ("unsupported RPF9 payload cipher {}", "cifra de dados RPF9 {} incompatível"),
    ("RPF9 payload cipher tables are unavailable", "tabelas de cifra dos dados RPF9 indisponíveis"),
    ("invalid RPF9 chunk table offset", "posição inválida da tabela de blocos RPF9"),
    ("RPF9 chunk table exceeds the index", "a tabela de blocos RPF9 excede o índice"),
    ("RPF9 chunks exceed the payload", "os blocos RPF9 excedem o tamanho dos dados"),
    ("RPF9 payload key {} is unavailable", "chave {} dos dados RPF9 indisponível"),
    ("RPF9 payload prefix exceeds the stored data", "o prefixo RPF9 excede o tamanho armazenado"),
    ("RPF9 chunk exceeds the stored data", "o bloco RPF9 excede o tamanho armazenado"),
    ("RPF9 chunk size overflow", "o tamanho do bloco RPF9 excede o limite"),
    ("RPF9 zlib chunk did not reach its declared size", "o bloco zlib do RPF9 não atingiu o tamanho declarado"),
    ("unsupported RPF9 chunk codec {}", "codec de bloco RPF9 {} incompatível"),
    ("RPF9 chunk size mismatch", "o tamanho do bloco RPF9 diverge do declarado"),
    ("RPF9 padding exceeds the stored data", "o preenchimento RPF9 excede o tamanho armazenado"),
    ("RPF9 payload decoded to {} bytes, expected {}", "os dados RPF9 geraram {} bytes, mas eram esperados {}"),
    ("invalid reference width", "largura de referência inválida"),
    ("invalid entry matrix", "matriz de entradas inválida"),
    ("column exceeds the index", "coluna excede o índice"),
    ("entry {}: reference outside the column", "entrada {}: referência fora da coluna"),
    ("dictionary without a texture list", "dicionário sem lista de texturas"),
    ("truncated dictionary", "dicionário cortado"),
    ("invalid texture pointer", "ponteiro de textura inválido"),
    ("truncated texture", "textura cortada"),
    ("texture data outside the physical part", "textura com dados fora da parte física"),
    ("tiling mode {} not supported yet", "modo de tiling {} ainda não suportado"),
    ("invalid size", "tamanho inválido"),
    ("truncated pixel data", "dados de pixel cortados"),
    ("Too many vertices", "vértices demais"),
    ("Too many materials", "materiais demais"),
    ("Too many indices", "índices demais"),
    ("Inconsistent mesh layout", "estrutura da malha inconsistente"),
    ("Invalid indices", "índices inválidos"),
    ("Overlapping vertex ranges are not supported", "faixas de vértices sobrepostas não são suportadas"),
    ("Incomplete vertex ranges", "faixas de vértices incompletas"),
    ("Skeleton exceeds GLB joint limit", "o esqueleto passa do limite de ossos do GLB"),
    ("No supported drawable in this asset", "nenhum modelo suportado neste arquivo"),
    ("Skeleton not found", "esqueleto não encontrado"),
    ("volume textures are not supported yet", "texturas 3D (volume) ainda não são suportadas"),
    ("texture size overflow", "estouro no tamanho da textura"),
    ("mip level out of range", "nível de mip fora do intervalo"),
];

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
    ("Animation reference: {}", "Referência da animação: {}"),
    ("custom", "personalizada"),
    ("human", "humana"),
    ("To change it, select a skeleton or a model in the results and assign it here.", "Para trocar, selecione um esqueleto ou um modelo nos resultados e associe-o aqui."),
    ("Use the human reference", "Usar a referência humana"),
    ("Another skeleton or model can be picked under Animation reference.", "Escolha outro esqueleto ou modelo em Referência da animação."),
    ("{} of {} · {}", "{} de {} · {}"),
    ("Replace texture…", "Substituir textura…"),
    ("Animation", "Animação"),
    ("Skeleton", "Esqueleto"),
    ("Model", "Modelo"),
    ("Human reference assets not found in this installation", "Recursos de referência humana não encontrados nesta instalação"),
    ("Use as skeleton", "Usar como esqueleto"),
    ("Use as model", "Usar como modelo"),
    ("{} frames · {} s · {} tracks · {} sequences", "{} quadros · {} s · {} canais · {} sequências"),
    ("Animation details; use Animation setup to play", "Detalhes da animação; use Configurar animação para reproduzir"),
    ("Animation details could not be read; see Hex", "Não foi possível ler os detalhes da animação; veja Hex"),
    ("Load the complete file to inspect animations", "Carregue o arquivo completo para examinar as animações"),
    ("Scripted", "Por script"),
    ("Reading scripts…", "Lendo scripts…"),
    ("{} · {}, {}, {} · script {}", "{} · {}, {}, {} · script {}"),
    ("Script: the natives it calls, by hash, then its code", "Script: as funções nativas que ele chama, por hash, e depois o código"),
    ("Load the complete file to list its code", "Carregue o arquivo completo para listar o código"),
    ("Its code is for a version of the game Chomp does not know", "O código é de uma versão do jogo que o Chomp não conhece"),
    ("Code · {} functions", "Código · {} funções"),
    ("Function {}", "Função {}"),
    ("The listing stops here: the script is too long", "A listagem para aqui: o script é longo demais"),
    ("Script {} · {} bytes of code", "Script {} · {} bytes de código"),
    ("{} calls to {} natives", "{} chamadas a {} funções nativas"),
    ("{}  {} args → {}  ×{}", "{}  {} argumentos → {}  ×{}"),
    ("Reading model…", "Lendo modelo…"),
    ("Cancel export · {}%", "Cancelar exportação · {}%"),
    ("Export", "Exportar"),
    ("Export…", "Exportar…"),
    ("Export GLB", "Exportar GLB"),
    ("Export GLB…", "Exportar GLB…"),
    ("Parts", "Partes"),
    ("Compositions", "Composições"),
    ("No part could be read", "Nenhuma parte pôde ser lida"),
    ("Vehicle not found", "Veículo não encontrado"),
    ("A vehicle's body and wheels, from its category's catalog. Relations lists both; Export GLB saves the vehicle with wheels.", "A carroceria e as rodas de um veículo, pelo catálogo da sua categoria. Relações lista os dois; Exportar GLB salva o veículo com as rodas."),
    ("Family", "Família"),
    ("Cars", "Carros"),
    ("Boats", "Barcos"),
    ("Trailers", "Reboques"),
    ("Flyers", "Aeronaves"),
    ("Motorbikes", "Motos"),
    ("Bicycles & scooters", "Bicicletas e patinetes"),
    ("Trains", "Trens"),
    ("Emergency", "Emergência"),
    ("Bus", "Ônibus"),
    ("Military", "Militares"),
    ("Quads", "Quadriciclos"),
    ("group:", "grupo:"),
    ("Paint and wheels are in the inspector", "Pinturas e rodas ficam no inspetor"),
    ("Variations", "Variações"),
    ("{} combinations", "{} combinações"),
    ("Paint", "Pintura"),
    ("Wheels", "Rodas"),
    ("Livery", "Livery"),
    ("Wear", "Desgaste"),
    ("Playable", "Jogáveis"),
    ("Story & missions", "História e missões"),
    ("Animals", "Animais"),
    ("Population", "População"),
    ("Parts & heads", "Peças e cabeças"),
    ("Uncategorized", "Sem categoria"),
    ("Birds", "Aves"),
    ("Mammals", "Mamíferos"),
    ("Fish", "Peixes"),
    ("Reptiles", "Répteis"),
    ("Amphibians", "Anfíbios"),
    ("Crustaceans", "Crustáceos"),
    ("Insects", "Insetos"),
    ("Class", "Classe"),
    ("class:", "classe:"),
    ("Profiles and outfits are in the inspector", "Perfis e roupas ficam no inspetor"),
    ("Profile", "Perfil"),
    ("{} outfits", "{} roupas"),
    ("Default outfit", "Roupa padrão"),
    ("Hair", "Cabelo"),
    ("{} hairstyles", "{} cabelos"),
    ("Default hair", "Cabelo padrão"),
    ("No hair", "Sem cabelo"),
    ("Beard", "Barba"),
    ("{} beards", "{} barbas"),
    ("Default beard", "Barba padrão"),
    ("No beard", "Sem barba"),
    ("Wardrobe", "Guarda-roupa"),
    ("{} parts", "{} peças"),
    ("As worn", "Original"),
    ("Reset all", "Desfazer tudo"),
    ("Worn by this character", "Usada por este personagem"),
    ("Outfit reference unavailable", "Referência de roupa indisponível"),
    ("Default", "Padrão"),
    ("Catalog default", "Padrão do catálogo"),
    ("Street", "Rua"),
    ("Sport", "Esportivo"),
    ("SUV", "SUV"),
    ("Muscle", "Muscle"),
    ("Off-road", "Off-road"),
    ("Classic", "Clássico"),
    ("Race", "Corrida"),
    ("Truck / Industrial", "Caminhão / Industrial"),
    ("Motorbike", "Moto"),
    ("Bicycle", "Bicicleta"),
    ("Aircraft", "Aeronave"),
    ("None (body only)", "Nenhuma (só carroceria)"),
    ("Paints are the vehicle's looks in the game's data; GLB export uses the active variation.", "As pinturas são as aparências do veículo nos dados do jogo; a exportação GLB leva a variação atual."),
    ("Look {}", "Aparência {}"),
    ("{} parts · {} compositions. Relations lists them; Export GLB puts them together, as the default outfit wears them.", "{} partes · {} composições. Relações lista cada uma; Exportar GLB monta o conjunto, com a roupa padrão."),
    ("Export as", "Exportar como"),
    ("{} file", "Arquivo {}"),
    ("MP4 video", "Vídeo MP4"),
    ("PNG image", "Imagem PNG"),
    ("DDS texture", "Textura DDS"),
    ("All textures as PNG", "Todas as texturas em PNG"),
    ("All textures as DDS", "Todas as texturas em DDS"),
    ("DDS saved · {}", "DDS salvo · {}"),
    ("Save DDS failed: {}", "Salvar DDS falhou: {}"),
    ("{} of {} files saved · {}", "{} de {} arquivos salvos · {}"),
    ("Normal map", "Mapa normal"),
    ("Layer {} of {}", "Camada {} de {}"),
    ("Cube {} of {} · {}", "Cubo {} de {} · {}"),
    ("{} of {} textures saved · {}", "{} de {} texturas salvas · {}"),
    ("Add to GLB assembly", "Adicionar à montagem GLB"),
    ("Remove from GLB assembly", "Remover da montagem GLB"),
    ("GLB assembly ({} pieces)", "Montagem GLB ({} peças)"),
    ("Clear GLB assembly", "Limpar montagem GLB"),
    ("Character as GLB, with deformation", "Personagem em GLB, com deformação"),
    ("Character as GLB, as in the game", "Personagem em GLB, como no jogo"),
    ("Drag to look · WASD to fly · Q/E for altitude · Shift to speed up · click a model to select", "Arraste para olhar · WASD para voar · Q/E para altitude · Shift para acelerar · clique em um modelo para selecionar"),
    ("{} of {} placements · {} map files", "{} de {} posicionamentos · {} arquivos de mapa"),
    ("No supported map region with matching models was found.", "Nenhuma região compatível com modelos correspondentes foi encontrada."),
    ("Indexing map destinations…", "Indexando destinos do mapa…"),
    ("Search a district or enter X, Y", "Busque um bairro ou digite X, Y"),
    ("No map destinations found.", "Nenhum destino encontrado."),
    ("Map 2D", "Mapa 2D"),
    ("Top view", "Vista superior"),
    ("Tilted view", "Vista inclinada"),
    ("Map", "Mapa"),
    ("Fullscreen", "Tela cheia"),
    ("Exit fullscreen", "Sair da tela cheia"),
    ("Placement LOD {}", "LOD da instância {}"),
    ("Placement source", "Origem do posicionamento"),
    ("Model archive: {}", "Arquivo do modelo: {}"),
    ("Open in search", "Abrir na busca"),
    ("No 3D coverage at this point.", "Este ponto não tem cobertura 3D."),
    ("View 3D", "Ver em 3D"),
    ("Reading map cartography…", "Lendo a cartografia do mapa…"),
    ("Map cartography unavailable.", "Cartografia do mapa indisponível."),
    ("Left drag to pan · Scroll to zoom · Right-click to travel", "Arraste com o esquerdo para mover · Role para ampliar · Clique com o direito para viajar"),
    ("Traveling…", "Viajando…"),
    ("Finding map region…", "Localizando a região do mapa…"),
    ("Finding map assets…", "Localizando os recursos do mapa…"),
    ("Loading models and textures…", "Carregando modelos e texturas…"),
    ("Preparing terrain…", "Preparando o terreno…"),
    ("Preparing the first frame…", "Preparando a primeira imagem…"),
    ("Reading map placements…", "Lendo posições do mapa…"),
    ("Choose a game folder to view a map.", "Escolha uma pasta do jogo para visualizar um mapa."),
    ("Open asset", "Abrir asset"),
    ("Open map region", "Abrir região do mapa"),
    ("World map", "Mapa do mundo"),
    ("Map options", "Opções do mapa"),
    ("Detail level", "Nível de detalhe"),
    ("Time of day", "Horário do dia"),
    ("Noon", "Meio-dia"),
    ("Morning", "Manhã"),
    ("Golden", "Dourado"),
    ("Dusk", "Crepúsculo"),
    ("Weather", "Clima"),
    ("Clear sky", "Céu limpo"),
    ("Cloudy", "Nublado"),
    ("Overcast", "Encoberto"),
    ("Water", "Água / Mar"),
    ("On", "Ligado"),
    ("Off", "Desligado"),
    ("Graphics", "Gráficos"),
    ("Resolution", "Resolução"),
    ("Native", "Nativa"),
    ("720p", "720p"),
    ("1080p", "1080p"),
    ("1440p", "1440p"),
    ("4K", "4K"),
    ("Anti-aliasing", "Anti-serrilhamento"),
    ("TAA", "TAA"),
    ("MSAA 4x", "MSAA 4x"),
    ("Shadows", "Sombras"),
    ("Ambient occlusion", "Oclusão de ambiente"),
    ("Clouds", "Nuvens"),
    ("VSync", "VSync"),
    ("Interiors", "Interiores"),
    ("Interior", "Interior"),
    ("Inside", "Dentro"),
    ("Loading…", "Carregando…"),
    ("{} base entities", "{} entidades base"),
    ("Entity sets", "Conjuntos de entidades"),
    ("Defaults", "Padrão"),
    ("All", "Todos"),
    ("default", "padrão"),
    ("No optional entity sets in this interior.", "Sem conjuntos de entidades opcionais neste interior."),
    ("Approach or enter an interior to inspect entity sets.", "Aproxime-se ou entre em um interior para inspecionar os conjuntos de entidades."),
    ("Approximate terrain", "Terreno aproximado"),
    ("{} terrain models · {} unique assets", "{} modelos de terreno · {} assets únicos"),
    ("GLB model", "Modelo GLB"),
    ("GLB saved · {}", "GLB salvo · {}"),
    (" · {} bones not found in any skeleton, placed by their vertices", " · {} ossos não encontrados em nenhum esqueleto, posicionados pelos vértices"),
    ("GLB export failed: {}", "Falha ao exportar GLB: {}"),
    ("All sounds as WAV", "Todos os sons em WAV"),
    ("All tracks in one WAV", "Todas as faixas em um WAV"),
    ("All tracks", "Todas as faixas"),
    ("{} together", "{} juntas"),
    ("{} tracks together · {} Hz · {} s", "{} faixas juntas · {} Hz · {} s"),
    ("these sounds cannot be put together", "não é possível juntar estes sons"),
    ("Ogg Opus holds only Opus sounds", "Ogg Opus só guarda sons em Opus"),
    ("All sounds as Ogg Opus", "Todos os sons em Ogg Opus"),
    ("Audio saved · {} · {}", "Áudio salvo · {} · {}"),
    ("Audio export failed: {}", "Falha ao exportar o áudio: {}"),
    ("{} of {} sounds saved · {}", "{} de {} sons salvos · {}"),
    ("cancelled", "cancelado"),
    (" · {} failed: {}", " · {} falharam: {}"),
    ("sound too long for WAV", "som longo demais para WAV"),
    ("Show subtitles", "Mostrar legendas"),
    ("Hide subtitles", "Ocultar legendas"),
    ("Show BVH", "Mostrar BVH"),
    ("Hide BVH", "Ocultar BVH"),
    ("Reading BVH…", "Lendo BVH…"),
    ("Level {} of {}", "Nível {} de {}"),
    ("{} leaves · {} of {} triangles covered", "{} folhas · {} de {} triângulos cobertos"),
    ("The outer box differs from the one stored in the BVH.", "A caixa externa difere da armazenada na BVH."),
    ("Reference model: {}", "Modelo de referência: {}"),
    ("View model", "Ver modelo"),
    ("Linked model", "Modelo vinculado"),
    ("Linked BVH", "BVH vinculada"),
    ("Reset view", "Redefinir vista"),
    ("Plain", "Liso"),
    ("Textures", "Texturas"),
    ("Color by material", "Colorir por material"),
    ("Drag to turn · right-drag to move · wheel to zoom", "Arraste para girar · botão direito para mover · roda para zoom"),
    ("3D preview unavailable: {}", "Prévia 3D indisponível: {}"),
    ("{} vertices · {} triangles · {} parts · {} ms", "{} vértices · {} triângulos · {} partes · {} ms"),
    // Kinds and query words
    ("MODEL", "MODELO"),
    ("TEXTURE", "TEXTURA"),
    ("ANIMATION", "ANIMAÇÃO"),
    ("AUDIO", "ÁUDIO"),
    ("VIDEO", "VÍDEO"),
    ("DATA", "DADOS"),
    ("ASSEMBLY", "CONJUNTO"),
    ("assembly", "conjunto"),
    ("VEHICLE", "VEÍCULO"),
    ("CHARACTER", "PERSONAGEM"),
    ("character", "personagem"),
    ("vehicle", "veículo"),
    ("type:", "tipo:"),
    ("in:", "no:"),
    ("world", "mundo"),
    ("favorites", "favoritos"),
    ("Search in", "Buscar em"),
    ("format:", "formato:"),
    ("texture", "textura"),
    ("animation", "animação"),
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
    ("encoded RPF9 payload", "dados RPF9 codificados"),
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
    ("Game not connected", "Jogo não conectado"),
    ("The live bridge comes in a later phase.", "A ponte ao vivo chega numa fase seguinte."),
    ("Open {}: the viewer comes with the archive reader.", "Abrir {}: o visualizador chega com o leitor de archives."),
    ("Find in game: needs the live bridge.", "Achar no jogo: precisa da ponte ao vivo."),
    ("No installation", "Sem instalação"),
    ("Search assets, commands and mods", "Buscar assets, comandos e mods"),
    ("{} of {} entries · filter {} ms", "{} de {} entradas · filtro {} ms"),
    ("Indexing game files…", "Indexando os arquivos do jogo…"),
    ("Cancel indexing", "Cancelar indexação"),
    ("Indexing", "Indexando"),
    ("No game folder", "Nenhuma pasta do jogo"),
    ("Preparing", "Preparando"),
    ("Reading the archives", "Lendo os arquivos"),
    ("Building the catalog", "Montando o catálogo"),
    ("Step {} of {} · {}", "Etapa {} de {} · {}"),
    ("{} of {} captured indexes · {} of {} of names", "{} de {} índices capturados · {} de {} de nomes"),
    ("{} of {} of catalogs read", "{} de {} de catálogos lidos"),
    ("Opening the folder…", "Abrindo a pasta…"),
    ("{} of {} archives · {} of {} read", "{} de {} arquivos · {} de {} lidos"),
    ("Available when the index is ready", "Disponível quando o índice terminar"),
    ("{} indexed archives of {} · {} entries · read in {} ms", "{} archives com índice de {} · {} entradas · lido em {} ms"),
    ("No game folder chosen", "Nenhuma pasta do jogo escolhida"),
    ("Search", "Buscar"),
    ("Open", "Abrir"),
    ("Results", "Resultados"),
    ("Clear", "Limpar"),
    ("Replace", "Substituir"),
    ("Find in game", "Achar no jogo"),
    ("Back", "Voltar"),
    ("No folder chosen", "Nenhuma pasta escolhida"),
    ("Choose the folder with common.rpf and levels.rpf", "Escolha a pasta onde estão common.rpf e levels.rpf"),
    ("Game folder", "Pasta do jogo"),
    ("Change folder", "Trocar pasta"),
    ("Installation detected", "Instalação detectada"),
    ("Library", "Biblioteca"),
    ("Search, filter and preview every asset in the archives.", "Busque, filtre e visualize cada asset dos archives."),
    ("Open library", "Abrir biblioteca"),
    ("World", "Mundo"),
    ("Walk the game map in 3D with its placed objects.", "Percorra o mapa do jogo em 3D com seus objetos posicionados."),
    ("Open world", "Abrir mundo"),
    ("Index ready", "Índice pronto"),
    ("· {} files · {} of {} archives indexed", "· {} arquivos · {} de {} archives indexados"),
    ("Content", "Conteúdo"),
    ("Reading", "Leitura"),
    ("Archives with errors", "Archives com erro"),
    ("Unidentified format", "Formato não identificado"),
    ("These open in the hex viewer.", "Esses abrem no visualizador hexadecimal."),
    ("Known names", "Nomes conhecidos"),
    ("{} of {} files have a name · the rest show as a code (hash)", "{} de {} arquivos têm nome · o resto aparece como código (hash)"),
    ("Shortcuts", "Atalhos"),
    ("Search an asset by name", "Buscar um asset pelo nome"),
    ("Choose folder…", "Escolher pasta…"),
    ("no index", "sem índice"),
    ("Clear filters", "Limpar filtros"),
    ("error", "erro"),
    ("none", "nenhum"),
    ("Format", "Formato"),
    ("All formats", "Todos os formatos"),
    ("· {} results", "· {} resultados"),
    ("Name", "Nome"),
    ("Thumbnail size", "Tamanho da miniatura"),
    ("Thumbnail: {}", "Miniatura: {}"),
    ("+{} types · filters", "+{} tipos · filtros"),
    ("Filters", "Filtros"),
    ("Known", "Conhecido"),
    ("known", "conhecido"),
    ("Hash only", "Só hash"),
    ("selected", "selecionados"),
    ("Export selection", "Exportar seleção"),
    ("Default format of each type", "Formato padrão de cada tipo"),
    ("Original bytes", "Bytes originais"),
    ("Keep folder structure", "Manter estrutura de pastas"),
    ("archive/folder/file, as in the game. Without it, everything goes in one folder.", "archive/pasta/arquivo, como no jogo. Sem isso, tudo vai numa pasta só."),
    ("Runs in the background; progress shows here.", "Roda em segundo plano; o progresso aparece aqui."),
    ("an assembly has no bytes of its own; export it from the detail panel", "um conjunto não tem bytes próprios; exporte-o pelo painel de detalhes"),
    ("Sort", "Ordenar"),
    ("Small", "Pequena"),
    ("Medium", "Média"),
    ("Large", "Grande"),
    ("Extra large", "Extra grande"),
    ("Archive order", "Ordem do arquivo"),
    ("Type", "Tipo"),
    ("Size", "Tamanho"),
    ("List", "Lista"),
    ("Grid", "Grade"),
    ("Modified", "Modificado"),
    ("Nothing found", "Nada encontrado"),
    ("Try another term or remove the type filter.", "Tente outro termo ou tire o filtro de tipo."),
    ("{} · {} in archive · offset {}", "{} · {} no archive · offset {}"),
    ("Revert", "Reverter"),
    ("Open a model in the Browser and replace one of its textures to make the first one.", "Abra um modelo no Navegador e substitua uma das texturas dele para criar o primeiro."),
    ("Replace works on model textures for now: open a model and pick one of its textures.", "Por enquanto, Substituir funciona com texturas de modelos: abra um modelo e escolha uma das texturas."),
    ("Choose a PNG", "Escolha um PNG"),
    ("Texture replaced · the picture was scaled to {}", "Textura substituída · a imagem foi redimensionada para {}"),
    ("Texture replaced", "Textura substituída"),
    ("Replace failed: {}", "Substituir falhou: {}"),
    ("Texture back to the game's", "Textura de volta à original do jogo"),
    ("Could not save the mod: {}", "Não foi possível salvar o mod: {}"),
    ("Choose where the patches go", "Escolha onde salvar os patches"),
    ("Building the mod…", "Gerando o mod…"),
    ("Built · {} textures · {} patches · {}", "Gerado · {} texturas · {} patches · {}"),
    ("{} left out ({}: {})", "{} de fora ({}: {})"),
    ("Build failed: {}", "Falha ao gerar: {}"),
    ("Replaced", "Substituída"),
    ("PNG…", "PNG…"),
    ("Textures · {}", "Texturas · {}"),
    ("not in this game folder", "não está nesta pasta do jogo"),
    ("Remove", "Remover"),
    ("Patches written to {}. Run the game with VICTORY_FILE_PATCH set to the spec ({} characters, also in spec.txt).", "Patches gravados em {}. Rode o jogo com VICTORY_FILE_PATCH igual à spec ({} caracteres, também em spec.txt)."),
    ("The spec is longer than an environment variable can hold (32,767 characters): replace fewer textures, or build them in parts.", "A spec é maior do que uma variável de ambiente comporta (32.767 caracteres): substitua menos texturas ou gere em partes."),
    ("Copy spec", "Copiar spec"),
    ("Spec copied", "Spec copiada"),
    ("Mod", "Mod"),
    ("{} textures replaced", "{} texturas substituídas"),
    ("Building…", "Gerando…"),
    ("Build patches…", "Gerar patches…"),
    ("Replace…", "Substituir…"),
    ("View", "Visualizar"),
    ("Collapse", "Recolher"),
    ("Expand", "Expandir"),
    ("Opening video…", "Abrindo vídeo…"),
    ("Reading…", "Lendo…"),
    ("Showing the first {} of {}", "Mostrando os primeiros {} de {}"),
    ("No viewer for this format yet · see Hex", "Sem visualizador para este formato ainda · veja Hex"),
    ("Relations", "Relações"),
    ("Relations {}", "Relações {}"),
    ("Find what uses this entry", "Buscar quem usa este arquivo"),
    ("The first search reads all the game's data; the result is kept.", "A primeira busca lê os dados do jogo todo; o resultado fica guardado."),
    ("Reading file relations… {}%", "Lendo relações entre arquivos… {}%"),
    ("File relations: {} · {} s", "Relações entre arquivos: {} · {} s"),
    ("Finding file names (first time only)… {}%", "Descobrindo nomes dos arquivos (só na primeira vez)… {}%"),
    ("The game's archives keep a code (hash) for each file, not its name. Files with a name can be searched and browsed by it.", "Os archives do jogo guardam um código (hash) para cada arquivo, não o nome. Os arquivos com nome podem ser buscados e navegados por ele."),
    ("Finding the other names in the game's files… {}%", "Descobrindo os outros nomes nos arquivos do jogo… {}%"),
    ("Only once for each version of the game, in the background: it takes several minutes and Chomp can be used meanwhile. The names are kept for next time.", "Só uma vez para cada versão do jogo, em segundo plano: leva alguns minutos e dá para usar o Chomp enquanto isso. Os nomes ficam guardados para as próximas vezes."),
    ("{} more files have names", "Mais {} arquivos com nome"),
    ("Reload to show", "Recarregar para mostrar"),
    ("Text search: {} lines · {} s", "Busca por texto: {} linhas · {} s"),
    ("text:", "texto:"),
    ("Localized text: key and string", "Texto localizado: chave e frase"),
    ("and {} more", "e mais {}"),
    ("Used by", "Usado em"),
    ("Uses", "Usa"),
    ("empty image", "imagem vazia"),
    ("PNG saved · {}", "PNG salvo · {}"),
    ("Save PNG failed: {}", "Salvar PNG falhou: {}"),
    ("Empty dictionary", "Dicionário vazio"),
    ("unnamed", "sem nome"),
    (" · {} layers", " · {} camadas"),
    (" · cube map", " · cubemap"),
    (" · volume", " · volume 3D"),
    ("Decoding…", "Decodificando…"),
    ("Click a byte to see what it stands for.", "Clique num byte para ver o que ele representa."),
    ("None", "Nenhuma"),
    ("Settings", "Configurações"),
    ("General", "Geral"),
    ("Folders", "Pastas"),
    ("Extraction", "Extração"),
    ("Visual 3D", "Visual 3D"),
    ("Chomp version", "Versão do Chomp"),
    ("The interface's language and about this version.", "Idioma da interface e sobre esta versão."),
    ("Interface language", "Idioma da interface"),
    ("Copied", "Copiado"),
    ("Copy info", "Copiar info"),
    ("Open folder", "Abrir pasta"),
    ("Settings and cache", "Configurações e cache"),
    ("As stored", "Como está"),
    ("What Export (X) writes. The Export menu always offers every format an entry can be written in.", "Formato padrão ao exportar (X). O menu Exportar sempre oferece todos os formatos possíveis para a entrada."),
    ("3D models", "Modelos 3D"),
    ("Audio", "Áudio"),
    ("Model quality", "Qualidade dos modelos"),
    ("Higher reads textures in more detail and uses more memory.", "Mais alta lê texturas com mais detalhe e usa mais memória."),
    ("World detail", "Detalhe do mundo"),
    ("Higher loads more detailed LODs and uses more memory.", "Mais alto carrega LODs mais detalhados e usa mais memória."),
    ("How far the game's detail levels reach.", "Até onde chegam os níveis de detalhe do jogo."),
    ("Native follows the window.", "Nativa acompanha a janela."),
    ("How the World and the model viewer draw. The World's Visual menu edits the same values.", "Vale para o mundo e para a visualização de modelos. O menu Visual do mundo edita os mesmos valores."),
    ("Empty", "Vazio"),
    ("Clear now", "Limpar agora"),
    ("Cancel", "Cancelar"),
    ("Space used", "Espaço usado"),
    ("{} · {} files", "{} · {} arquivos"),
    ("Delete {} files ({})? They are rebuilt as needed.", "Apagar {} arquivos ({})? Eles são refeitos quando preciso."),
    ("Map fidelity", "Fidelidade do mapa"),
    ("Complete", "Completo"),
    ("Model fidelity", "Fidelidade dos modelos"),
    ("Original textures", "Texturas originais"),
    ("Mip", "Mip"),
    ("Cube", "Cubo"),
    ("Layer", "Camada"),
    ("Rebuild blue (2-channel normal)", "Reconstruir azul (normal de 2 canais)"),
    ("In the dictionary · {}", "No dicionário · {}"),
    ("{}×{} · mip {}", "{}×{} · mip {}"),
    (" · cube {}/{}", " · cubo {}/{}"),
    (" · face {}", " · face {}"),
    (" · layer {}/{}", " · camada {}/{}"),
    ("Shaded", "Sombreado"),
    ("Rendered", "Renderizado"),
    ("Sunlight, shadows and light through skin; slower to draw", "Luz do sol, sombras e luz na pele; mais lento de desenhar"),
    ("Wireframe", "Arame"),
    ("Normals", "Normais"),
    ("Vertex color", "Cor vért."),
    ("UV", "UV"),
    ("This model has no vertex colors", "Este modelo não tem cor de vértice"),
    ("This model has no texture coordinates", "Este modelo não tem coordenadas de textura"),
    ("Mesh normal as RGB (X, Y, Z)", "Normal da malha em RGB (X, Y, Z)"),
    ("Raw vertex color, no textures: often holds AO and masks", "Cor de vértice crua, sem texturas: costuma guardar AO e máscaras"),
    ("Texture coordinates: red is U, green is V", "Coordenadas de textura: vermelho é U, verde é V"),
    ("Capture PNG", "Capturar PNG"),
    ("PNG saved", "PNG salvo"),
    ("LOD", "LOD"),
    ("LOD {}", "LOD {}"),
    ("BVH collision", "Colisão BVH"),
    ("Open dictionary ›", "Abrir dicionário ›"),
    ("{} vert · {} tri · {} parts · {} ms", "{} vért · {} tri · {} partes · {} ms"),
    ("{} vert · {} tri · 1 part · {} ms", "{} vért · {} tri · 1 parte · {} ms"),
    ("Detail level {} could not be read: {}", "Não foi possível ler o nível de detalhe {}: {}"),
    ("Close", "Fechar"),
    ("Loading texture…", "Carregando textura…"),
    ("Texture preview", "Prévia da textura"),
    ("Float preview", "Destacar prévia"),
    ("Dock preview", "Encaixar prévia"),
    ("Preview in floating window", "Prévia na janela flutuante"),
    ("Test as model color", "Testar como cor no modelo"),
    ("Texture preview unavailable.", "Prévia da textura indisponível."),
    ("Low", "Leve"),
    ("Balanced", "Equilibrado"),
    ("High", "Alto"),
    ("Chomp only reads the chosen folder. Plain indexes of signed archives can go in %LOCALAPPDATA%\\chomp\\toc.", "O Chomp só lê a pasta escolhida. Índices em claro de archives assinados podem ser postos em %LOCALAPPDATA%\\chomp\\toc."),
    ("Language", "Idioma"),
    ("The interface's language. Names and file contents stay as the game has them.", "O idioma da interface. Nomes e conteúdo dos arquivos ficam como o jogo os tem."),
    ("When extracting", "Ao extrair"),
    ("Each file asks where to save, starting in the output folder.", "Cada arquivo pergunta onde salvar, começando na pasta de saída."),
    ("Files go to the output folder, in folders named after the archive's path.", "Os arquivos vão para a pasta de saída, em pastas com o caminho do archive."),
    ("Ask where to save", "Perguntar onde salvar"),
    ("Use the output folder", "Usar a pasta de saída"),
    ("Output folder", "Pasta de saída"),
    ("Cache", "Cache"),
    ("Map indexes, file format caches, text search, references and the file names found. Settings, mods and your own name lists are kept.", "Índices do mapa, cache de formatos, busca de texto, referências e os nomes de arquivos descobertos. Configurações, mods e suas próprias listas de nomes são mantidos."),
    ("Clear cache", "Limpar cache"),
    ("Cache is already empty.", "O cache já está vazio."),
    ("Cleared {} files ({}). Caches will rebuild automatically as needed.", "{} arquivos removidos ({}). Os caches serão reconstruídos automaticamente quando necessário."),
    ("Cancel MP4 · {}%", "Cancelar MP4 · {}%"),
    ("Exporting {}…", "Exportando {}…"),
    ("MP4 saved · {} · {}", "MP4 salvo · {} · {}"),
    (" · with faults: {} frames, {} audio tracks", " · com falhas: {} quadros, {} faixas de áudio"),
    ("MP4 export failed: {}", "Falha ao exportar MP4: {}"),
    ("FFmpeg not found: install it and put it on the PATH", "FFmpeg não encontrado: instale-o e coloque-o no PATH"),
    ("FFmpeg failed: {}", "O FFmpeg falhou: {}"),
    ("canceled", "cancelado"),
    ("Replay", "Repetir"),
    ("Pause", "Pausar"),
    ("Play", "Reproduzir"),
    ("Space", "Espaço"),
    ("Exit full screen", "Sair da tela cheia"),
    ("Full screen", "Tela cheia"),
    ("audio {} Hz, {} channels", "áudio {} Hz, {} canais"),
    ("no audio", "sem áudio"),
    ("Opening sound bank…", "Abrindo banco de som…"),
    ("stereo", "estéreo"),
    ("Previous", "Anterior"),
    ("Match {} of {} · line {}", "Resultado {} de {} · linha {}"),
    ("Frame {} / {}", "Quadro {} / {}"),
    ("{} · {} in archive", "{} · {} no archive"),
    ("{}×{} · {} fps · {} frames", "{}×{} · {} fps · {} quadros"),
    ("Video", "Vídeo"),
    ("Audio track", "Faixa de áudio"),
    ("{} Hz, {} channels", "{} Hz, {} canais"),
    ("Click the wave to seek", "Clique na onda para ir ao trecho"),
    ("Sound in the bank", "Som no banco"),
    ("Sound id", "ID do som"),
    ("Data", "Dados"),
    ("Favorites", "Favoritos"),
    ("Back to the world", "Voltar ao mundo"),
    ("1 position in the world", "1 posição no mundo"),
    ("1 placement", "1 posição"),
    ("{} positions in the world", "{} posições no mundo"),
    ("first at X {} Y {} Z {}", "primeira em X {} Y {} Z {}"),
    ("See in world", "Ver no mundo"),
    ("Only what appears in the world", "Só o que aparece no mundo"),
    ("World positions: {} models · {} s", "Posições no mundo: {} modelos · {} s"),
    ("Name hash", "Hash do nome"),
    ("Path hash", "Hash do caminho"),
    ("Offset", "Offset"),
    ("In archive", "No archive"),
    ("compressed", "comprimido"),
    ("as is", "como está"),
    ("yes", "sim"),
    ("Sounds in the bank", "Sons no banco"),
    ("Codec", "Codec"),
    ("Sample rate", "Taxa de amostragem"),
    ("Length", "Duração"),
    ("Channels", "Canais"),
    ("Picture", "Imagem"),
    ("Frame rate", "Taxa de quadros"),
    ("Frames", "Quadros"),
    ("Shown texture", "Textura mostrada"),
    ("Vertices", "Vértices"),
    ("Triangles", "Triângulos"),
    ("In the world", "No mundo"),
    ("{} placements", "{} posições"),
    ("{} entries", "{} entradas"),
    ("Loop", "Repetir"),
    ("Segment", "Trecho"),
    ("Start here", "Início aqui"),
    ("End here", "Fim aqui"),
    ("Sound is muted off 1×", "Sem som fora de 1×"),
    ("Export segment", "Exportar trecho"),
    ("the segment is empty", "o trecho está vazio"),
    ("Archive", "Archive"),
    ("Path", "Caminho"),
    ("Copied {}", "Copiado: {}"),
    ("Next", "Próximo"),
    ("no audio output", "sem saída de áudio"),
    ("sound bank too big to open ({} MB)", "banco de som grande demais para abrir ({} MB)"),
    ("bank without sounds ({} streams)", "banco sem sons ({} streams)"),
    ("no packets", "sem pacotes"),
    ("{} is not decoded yet", "{} ainda não é decodificado"),
    ("audio format {} not supported", "formato de áudio {} não suportado"),
    ("{} FPS · {} ms", "{} FPS · {} ms"),
    ("Scene", "Cena"),
    ("Frame", "Enquadrar"),
    ("Isolate", "Isolar"),
    ("Visual", "Visual"),
    ("Nothing matches in this sector.", "Nada corresponde neste setor."),
    ("No map files loaded yet.", "Nenhum arquivo de mapa carregado ainda."),
    ("Approach an interior to list its rooms.", "Aproxime-se de um interior para listar as salas."),
    ("click to enter", "clique para entrar"),
    ("Display", "Exibição"),
    ("Portals", "Portais"),
    ("Filter entities in the sector…", "Filtrar entidades no setor…"),
    ("Type X, Y to travel to coordinates.", "Digite X, Y para viajar até as coordenadas."),
    ("Saved cameras", "Câmeras e locais salvos"),
    ("No saved cameras yet.", "Nenhuma câmera salva ainda."),
    ("Name for the current camera…", "Nome da câmera atual…"),
    ("Save", "Salvar"),
    ("Terrain and roads", "Terreno e ruas"),
    ("Placed objects", "Objetos posicionados"),
    ("Distant horizon", "Horizonte distante"),
    ("Placed by scripts", "Colocados por scripts"),
    ("Layers", "Camadas"),
    ("Hiding terrain or objects reads the tiles again.", "Ocultar terreno ou objetos lê os blocos de novo."),
    ("Night", "Noite"),
    ("Time", "Hora"),
    ("Detail", "Detalhe"),
    ("Exit isolate", "Sair do isolamento"),
    ("Drag to look · WASD fly · Q/E altitude · Shift faster · click selects", "Arrastar olha · WASD voa · Q/E altitude · Shift acelera · Clique seleciona"),
    ("Loading sector", "Carregando setor"),
    ("Archetype", "Arquétipo"),
    ("Position", "Posição"),
    ("Map file", "Arquivo de mapa"),
    ("In Library", "Na biblioteca"),
    ("Selection", "Seleção"),
    ("Copy position", "Copiar posição"),
    ("Extract", "Extrair"),
    ("Camera {}", "Câmera {}"),
    ("{} · {} map files loaded", "{} · {} arquivos de mapa carregados"),
    ("Interiors · {}", "Interiores · {}"),
    ("Rooms · {}", "Salas · {}"),
    ("{} of {} active", "{} de {} ativos"),
    ("Room {}", "Sala {}"),
    ("{} places", "{} locais"),
    ("{} types read from the game", "{} tipos lidos do jogo"),
    ("{} tiles", "{} blocos"),
    ("1 tile", "1 bloco"),
    ("Sector layers", "Camadas do setor"),
    ("Statistics (F3)", "Estatísticas (F3)"),
    ("Same as weather", "Igual ao clima"),
    ("Sky", "Céu"),
    ("LOD distance", "Distância de LOD"),
    ("Rooms, portals and entity sets are in the scene tree (T), under each interior.", "Salas, portais e entity sets ficam na árvore da cena (T), dentro de cada interior."),
    ("{} in the world · {} loaded", "{} no mundo · {} carregados"),
    ("{} loaded", "{} carregados"),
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
            include_str!("app/audio_ui.rs"),
            include_str!("app/batch_ui.rs"),
            include_str!("app/browser_ui.rs"),
            include_str!("app/browser_extras.rs"),
            include_str!("app/texture_export_ui.rs"),
            include_str!("app/bvh_ui.rs"),
            include_str!("app/mods_ui.rs"),
            include_str!("app/model_viewer_ui.rs"),
            include_str!("app/channels_ui.rs"),
            include_str!("app/export_ui.rs"),
            include_str!("app/subs_ui.rs"),
            include_str!("app/world_panels.rs"),
            include_str!("app/settings_ui.rs"),
            include_str!("app/world_ui.rs"),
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

    /// Every error message in chomp-vfs's sources has a template in ERRORS.
    #[test]
    fn errors_cover_chomp_vfs() {
        let srcs = [
            include_str!("../../chomp-vfs/src/awc.rs"),
            include_str!("../../chomp-vfs/src/bvh.rs"),
            include_str!("../../chomp-vfs/src/dds.rs"),
            include_str!("../../chomp-vfs/src/entry_payload.rs"),
            include_str!("../../chomp-vfs/src/lib.rs"),
            include_str!("../../chomp-vfs/src/pamh.rs"),
            include_str!("../../chomp-vfs/src/pso.rs"),
            include_str!("../../chomp-vfs/src/rbf.rs"),
            include_str!("../../chomp-vfs/src/rpf9.rs"),
            include_str!("../../chomp-vfs/src/texture.rs"),
            include_str!("../../chomp-vfs/src/refs.rs"),
            include_str!("../../chomp-vfs/src/mesh.rs"),
            include_str!("../../chomp-vfs/src/ttdb.rs"),
            include_str!("../../chomp-vfs/src/encode.rs"),
            include_str!("../../chomp-vfs/src/gltf.rs"),
            include_str!("../../chomp-vfs/src/skin.rs"),
            include_str!("../../chomp-vfs/src/repack.rs"),
        ];
        let calls = ["err(\"", "err(format!(\"", "Error(\"", "Error(format!(\"", "fail(\"", "fail(format!(\"", "ok_or(\"", "Err(\"", "Err(format!(\"", "UnexpectedEof, \""];
        let mut missing = Vec::new();
        for src in srcs {
            for call in calls {
                let mut rest = src;
                while let Some(i) = rest.find(call) {
                    rest = &rest[i + call.len()..];
                    let msg = &rest[..rest.find('"').unwrap()];
                    // "{at:#x}" -> "{}"
                    let mut t = String::new();
                    let mut inside = false;
                    for c in msg.chars() {
                        match (c, inside) {
                            ('{', false) => inside = true,
                            ('}', true) => {
                                inside = false;
                                t.push_str("{}");
                            }
                            (_, true) => {}
                            _ => t.push(c),
                        }
                    }
                    if !ERRORS.iter().any(|(en, _)| *en == t) && !missing.contains(&t) {
                        missing.push(t);
                    }
                }
            }
        }
        assert!(missing.is_empty(), "no template for: {missing:#?}");
    }

    #[test]
    fn formats() {
        set_lang(Lang::Pt);
        assert_eq!(group(34402), "34.402");
        assert_eq!(dec(6.25, 1), "6,2");
        assert_eq!(trf("{} of {} entries · filter {} ms", &[&1, &"2", &dec(0.5, 1)]), "1 de 2 entradas · filtro 0,5 ms");
        assert_eq!(tr_label("zlib · resource · clip dictionary v1"), "zlib · recurso · dicionário de clips v1");
        assert_eq!(tr_label("resource 0x49 v3"), "recurso 0x49 v3");
        assert_eq!(tr_error("block +0x40: zlib stream does not end"), "bloco +0x40: fluxo zlib não termina");
        assert_eq!(tr_error("block +0x40: corrupt deflate stream"), "bloco +0x40: corrupt deflate stream");
        assert_eq!(tr_error("end at +0x10: 5 bytes expanded, 6 expected"), "fim em +0x10: 5 bytes expandidos, 6 esperados");
        assert_eq!(tr_error("not RPF9"), "não é RPF9");
        assert_eq!(tr_error("not RPF9 at all"), "not RPF9 at all");
        set_lang(Lang::En);
        assert_eq!(group(34402), "34,402");
        assert_eq!(tr_label("resource 0x49"), "resource 0x49");
    }
}
