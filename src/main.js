// APIs expostas por `withGlobalTauri: true` (tauri.conf.json).
const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;
const { open, ask, message } = window.__TAURI__.dialog;
const { revealItemInDir } = window.__TAURI__.opener;

const $ = (sel) => document.querySelector(sel);

const FASES = {
  movendo: "Movendo arquivos",
  listando: "Listando arquivos",
  parcial: "Comparando início dos arquivos",
  completo: "Calculando hash completo",
};

function formatarBytes(n) {
  const unidades = ["B", "KB", "MB", "GB", "TB"];
  let i = 0;
  while (n >= 1024 && i < unidades.length - 1) {
    n /= 1024;
    i++;
  }
  return `${n.toLocaleString("pt-BR", { maximumFractionDigits: i ? 2 : 0 })} ${unidades[i]}`;
}

/** Cria um elemento. Usa textContent (nunca innerHTML): caminhos podem ter qualquer caractere. */
function el(tag, { dataset, ...props } = {}, ...filhos) {
  const e = Object.assign(document.createElement(tag), props);
  if (dataset) Object.entries(dataset).forEach(([k, v]) => (e.dataset[k] = v));
  e.append(...filhos);
  return e;
}

// ---------- abas ----------
document.querySelectorAll(".aba").forEach((botao) =>
  botao.addEventListener("click", () => {
    document.querySelectorAll(".aba").forEach((b) => b.classList.toggle("ativa", b === botao));
    document.querySelectorAll(".painel").forEach((p) => (p.hidden = p.id !== botao.dataset.painel));
  }),
);

// ---------- escolha de pastas ----------
document.querySelectorAll("[data-escolher]").forEach((botao) =>
  botao.addEventListener("click", async () => {
    const pasta = await open({ directory: true, multiple: false });
    if (pasta) $(`#${botao.dataset.escolher}`).value = pasta;
  }),
);

// ---------- progresso ----------
const barra = $("#progresso");
const textoProgresso = $("#progresso-texto");

await listen("progresso", ({ payload: { fase, atual, total } }) => {
  if (total === 0) {
    barra.removeAttribute("value"); // barra indeterminada
    textoProgresso.textContent = `${FASES[fase] ?? fase}…`;
    return;
  }
  barra.max = total;
  barra.value = atual;
  textoProgresso.textContent = `${FASES[fase] ?? fase}: ${atual} de ${total}`;
});

// ---------- cache ----------
const CHAVE_USAR_CACHE = "usarCache";
let usarCacheConfig = localStorage.getItem(CHAVE_USAR_CACHE) !== "false"; // padrão: ligado
const usarCache = () => usarCacheConfig;

async function atualizarInfoCache() {
  try {
    const { entradas, caminho } = await invoke("info_cache");
    const info = $("#cache-info");
    info.textContent = `${entradas.toLocaleString("pt-BR")} hashes salvos`;
    info.title = caminho;
  } catch (erro) {
    $("#cache-info").textContent = "cache indisponível";
  }
}

/** Texto curto do tipo "1.234 hashes do cache, 56 calculados". */
function textoHashes({ doCache, calculados }) {
  const n = (x) => x.toLocaleString("pt-BR");
  return `${n(doCache)} hashes do cache, ${n(calculados)} calculados`;
}

$("#limpar-cache").addEventListener("click", async () => {
  const ok = await ask("Apagar todos os hashes salvos? A próxima análise vai ler tudo do disco de novo.", {
    title: "Limpar cache",
    kind: "warning",
  });
  if (!ok) return;
  await ocupado(() => invoke("limpar_cache"));
});

/** Executa uma tarefa longa travando os botões e tratando erros. */
let emAndamento = false;

async function ocupado(tarefa) {
  emAndamento = true;
  document.querySelectorAll("button").forEach((b) => (b.disabled = true));
  const inicio = performance.now();
  try {
    await tarefa();
    const s = ((performance.now() - inicio) / 1000).toFixed(1);
    textoProgresso.textContent = `Concluído em ${s} s.`;
  } catch (erro) {
    textoProgresso.textContent = "Erro.";
    await message(String(erro), { title: "Erro", kind: "error" });
  } finally {
    barra.value = barra.max;
    emAndamento = false;
    document.querySelectorAll("button").forEach((b) => (b.disabled = false));
    sincronizarAcoes();
    atualizarInfoCache();
  }
}

atualizarInfoCache();

function botaoMostrar(caminho) {
  return el("button", {
    className: "mini",
    title: "Mostrar no gerenciador de arquivos",
    textContent: "📂",
    onclick: () => revealItemInDir(caminho),
  });
}

// ---------- duplicados ----------
let grupos = []; // resultado completo da análise (menos o que foi para a lixeira)
let visiveis = []; // `grupos` sem os arquivos das pastas excluídas
let raizAnalisada = "";
let totalAnalisado = 0;
let ultimaContagem = null;
/** Pastas tiradas da análise: caminhos absolutos terminados em separador. */
const pastasExcluidas = new Set();
/** Pastas abertas na árvore, para manter o estado ao redesenhar. */
const pastasAbertas = new Set();
/**
 * Arquivos marcados na lista. Fica fora do DOM porque a lista é redesenhada a
 * cada mudança na árvore de pastas: sem isso, toda marcação se perdia.
 */
const marcados = new Set();

// Pastas repetidas (mesmo conteúdo, contando subpastas).
let gruposPastas = []; // resultado da análise (menos o que foi para a lixeira)
let visiveisPastas = []; // sem as pastas que estão dentro de pastas excluídas
const pastasMarcadas = new Set();
/** Visão ativa da lista: "arquivos", "pastas" ou "parecidas". */
let visao = "arquivos";

// Pastas possivelmente repetidas (similaridade ≥ limite, sem as idênticas).
let pares = []; // calculados no Rust sobre a última análise
let totalPares = 0; // pode ser maior que pares.length (o Rust limita a lista)
let visiveisPares = [];

/**
 * Pasta em foco (caminho terminado em separador) ou null. Com foco, a visão
 * Arquivos mostra só os grupos com cópia DENTRO e FORA dessa pasta.
 */
let pastaFoco = null;
const noFoco = (caminho) => pastaFoco !== null && caminho.startsWith(pastaFoco);

// Pastas contidas: todo o conteúdo de uma existe em outra (calculadas no Rust).
let contidas = [];
let totalContidas = 0;
let visiveisContidas = [];
const CHAVE_SIMILARIDADE = "similaridadeMinima";
const SIMILARIDADE_PADRAO = 90;
const similaridadeValida = (v) => Number.isFinite(v) && v > 0 && v <= 100;
let similaridadeMinima = (() => {
  const salvo = Number(localStorage.getItem(CHAVE_SIMILARIDADE));
  return similaridadeValida(salvo) ? salvo : SIMILARIDADE_PADRAO;
})();

const separador = () => (raizAnalisada.includes("/") || !raizAnalisada.includes("\\") ? "/" : "\\");
const comSeparador = (p) => (p.endsWith(separador()) ? p : p + separador());
const excluido = (caminho) => {
  for (const pasta of pastasExcluidas) if (caminho.startsWith(pasta)) return true;
  return false;
};

/**
 * Tira os arquivos das pastas excluídas, como se elas não tivessem sido
 * analisadas: um grupo que fica com menos de 2 cópias deixa de ser duplicado.
 */
function aplicarFiltro() {
  visiveis = grupos
    .map((g) => ({ ...g, caminhos: g.caminhos.filter((c) => !excluido(c)) }))
    .filter((g) => g.caminhos.length > 1);
  // Nunca deixar marcado um arquivo que não aparece: ele iria para a lixeira sem ser visto.
  const aparecem = new Set(visiveis.flatMap((g) => g.caminhos));
  for (const caminho of marcados) if (!aparecem.has(caminho)) marcados.delete(caminho);

  // Pasta dentro de uma pasta excluída (ou ela mesma excluída) sai do grupo.
  visiveisPastas = gruposPastas
    .map((g) => ({ ...g, caminhos: g.caminhos.filter((c) => !excluido(comSeparador(c))) }))
    .filter((g) => g.caminhos.length > 1);
  const pastasQueAparecem = new Set(visiveisPastas.flatMap((g) => g.caminhos));
  for (const pasta of pastasMarcadas) if (!pastasQueAparecem.has(pasta)) pastasMarcadas.delete(pasta);

  visiveisPares = pares.filter(
    (p) => !excluido(comSeparador(p.a.caminho)) && !excluido(comSeparador(p.b.caminho)),
  );
  visiveisContidas = contidas.filter(
    (p) => !excluido(comSeparador(p.contida.caminho)) && !excluido(comSeparador(p.contem.caminho)),
  );
}

/** Arquivos marcados que estão dentro da pasta (inclusive subpastas). */
const marcadosNaPasta = (pasta) => [...marcados].filter((caminho) => caminho.startsWith(pasta));

function atualizarDuplicados() {
  aplicarFiltro();
  atualizarContadoresArvore();
  renderizarDuplicados();
}

/**
 * Para cada pasta (caminho com separador no fim): quantos arquivos repetidos
 * VISÍVEIS ela tem, separados em "com cópia fora dela" e "repetidos só dentro".
 * É a mesma conta da barra de foco, então os dois números batem.
 */
function contagensPorPasta() {
  const sep = separador();
  const base = comSeparador(raizAnalisada);
  const mapa = new Map();
  for (const g of visiveis) {
    const noGrupo = new Map(); // pasta → quantas cópias deste grupo estão nela
    for (const c of g.caminhos) {
      if (!c.startsWith(base)) continue;
      let pasta = base;
      for (const nome of c.slice(base.length).split(sep).slice(0, -1)) {
        pasta += nome + sep;
        noGrupo.set(pasta, (noGrupo.get(pasta) ?? 0) + 1);
      }
    }
    for (const [pasta, n] of noGrupo) {
      const e = mapa.get(pasta) ?? { fora: 0, dentro: 0 };
      if (n < g.caminhos.length) e.fora += n;
      else e.dentro += n;
      mapa.set(pasta, e);
    }
  }
  return mapa;
}

function atualizarContadoresArvore() {
  const mapa = contagensPorPasta();
  document.querySelectorAll("#dup-arvore .pasta-linha").forEach((linha) => {
    const contador = linha.querySelector(".contador");
    const e = mapa.get(linha.dataset.pasta);
    const total = e ? e.fora + e.dentro : 0;
    contador.textContent = total ? total.toLocaleString("pt-BR") : "–";
    contador.title = total
      ? `${plural(total, "arquivo repetido", "arquivos repetidos")} nesta pasta (com subpastas): ` +
        `${e.fora} com cópia fora dela, ${e.dentro} repetidos só aqui dentro`
      : "Nenhum arquivo repetido visível (a pasta ou suas cópias podem estar excluídas)";
  });
}

function renderizarDuplicados() {
  const espaco = visiveis.reduce((s, g) => s + g.tamanho * (g.caminhos.length - 1), 0);
  const redundantes = visiveis.reduce((s, g) => s + g.caminhos.length - 1, 0);
  const partes = [];
  if (grupos.length === 0) {
    partes.push("Nenhum arquivo duplicado encontrado.");
  } else {
    partes.push(
      `${totalAnalisado} arquivos analisados`,
      `${visiveis.length} grupos`,
      `${redundantes} cópias redundantes`,
      `${formatarBytes(espaco)} recuperáveis`,
    );
    if (visiveisPastas.length) partes.push(`${visiveisPastas.length} grupos de pastas repetidas`);
    if (visiveisPares.length) {
      partes.push(`${visiveisPares.length} pares de pastas parecidas (≥ ${formatarPct(similaridadeMinima)}%)`);
    }
    if (visiveisContidas.length) partes.push(`${visiveisContidas.length} pastas contidas em outras`);
    const ocultos = grupos.length - visiveis.length;
    if (ocultos) partes.push(`${ocultos} grupos ocultos por pastas excluídas`);
  }
  if (ultimaContagem) partes.push(textoHashes(ultimaContagem));
  $("#dup-resumo").textContent = partes.join(" · ");
  // Depois da primeira análise a barra de ações fica sempre visível, mesmo
  // que as pastas excluídas ocultem todos os grupos.
  $("#dup-acoes").hidden = !raizAnalisada;

  $("#cont-arquivos").textContent = visiveis.length;
  $("#cont-pastas").textContent = visiveisPastas.length;
  $("#cont-parecidas").textContent = visiveisPares.length;
  $("#cont-contidas").textContent = visiveisContidas.length;
  sincronizarAcoes();
  document.querySelectorAll("[data-visao]").forEach((b) => {
    const ativa = b.dataset.visao === visao;
    b.classList.toggle("ativo", ativa);
    b.ariaSelected = String(ativa);
  });

  if (visao === "contidas") {
    const itens = visiveisContidas.map((p, i) => cartaoContida(p, i));
    if (totalContidas > contidas.length) {
      itens.unshift(
        el("p", {
          className: "vazio",
          textContent: `Mostrando as ${contidas.length} maiores de ${totalContidas} pastas contidas.`,
        }),
      );
    }
    $("#dup-lista").replaceChildren(
      ...(itens.length
        ? itens
        : [el("p", { className: "vazio", textContent: "Nenhuma pasta tem todo o seu conteúdo dentro de outra." })]),
    );
    return;
  }

  if (visao === "parecidas") {
    const itens = visiveisPares.map((p, i) => cartaoParecidas(p, i));
    if (totalPares > pares.length) {
      itens.unshift(
        el("p", {
          className: "vazio",
          textContent:
            `Mostrando os ${pares.length} pares mais parecidos de ${totalPares}. ` +
            "Aumente a similaridade mínima para refinar.",
        }),
      );
    }
    $("#dup-lista").replaceChildren(
      ...(itens.length
        ? itens
        : [
            el("p", {
              className: "vazio",
              textContent: `Nenhum par de pastas com ${formatarPct(similaridadeMinima)}% ou mais de similaridade.`,
            }),
          ]),
    );
    return;
  }

  if (visao === "pastas") {
    $("#dup-lista").replaceChildren(
      ...(visiveisPastas.length
        ? visiveisPastas.map((g, i) => grupoDePastas(g, i))
        : [el("p", { className: "vazio", textContent: "Nenhuma pasta repetida encontrada." })]),
    );
    return;
  }

  renderizarBarraFoco();
  const comIndice = visiveis.map((g, i) => [g, i]);
  if (!pastaFoco) {
    $("#dup-lista").replaceChildren(...comIndice.map(([g, i], posicao) => cartaoGrupoDeArquivos(g, i, posicao)));
    return;
  }
  const comFora = comIndice.filter(([g]) => gruposDoFoco(g));
  const internos = comIndice.filter(([g]) => grupoInterno(g));
  if (comFora.length + internos.length === 0) {
    $("#dup-lista").replaceChildren(
      el("p", { className: "vazio", textContent: "Nenhum arquivo repetido nesta pasta." }),
    );
    return;
  }
  const secao = (titulo, itens) =>
    itens.length
      ? [el("h3", { className: "titulo-secao", textContent: titulo }), ...itens.map(([g, i], p) => cartaoGrupoDeArquivos(g, i, p))]
      : [];
  $("#dup-lista").replaceChildren(
    ...secao(`Com cópia fora desta pasta (${plural(comFora.length, "grupo", "grupos")})`, comFora),
    ...secao(`Repetidos só dentro desta pasta (${plural(internos.length, "grupo", "grupos")})`, internos),
  );
}

function cartaoGrupoDeArquivos(g, i, posicao) {
  return el(
    "details",
    { className: "grupo", open: posicao < 50 },
    el(
      "summary",
      {},
      el("button", {
        type: "button",
        className: "acao-grupo",
        textContent: "Mover grupo para a lixeira",
        title: "Move TODAS as cópias deste arquivo para a lixeira (pede confirmação)",
        onclick: (e) => {
          e.preventDefault(); // não abre/fecha o cartão
          e.stopPropagation();
          descartarGrupo(g);
        },
      }),
      el("strong", { textContent: `${g.caminhos.length} cópias` }),
      ` · ${formatarBytes(g.tamanho)} cada`,
      el("code", { textContent: g.hash.slice(0, 12) }),
    ),
    ...g.caminhos.map((caminho) => linhaMarcavel(caminho, i, marcados)),
  );
}

/** Manda todas as cópias visíveis de um grupo para a lixeira, depois de confirmar. */
async function descartarGrupo(g) {
  const nome = g.caminhos[0].split(/[\\/]/).pop();
  const completo = grupos.find((x) => x.hash === g.hash);
  const ocultas = completo ? completo.caminhos.length - g.caminhos.length : 0;

  const MAX_LISTADAS = 8;
  const lista = g.caminhos.slice(0, MAX_LISTADAS).map((c) => `• ${c}`);
  if (g.caminhos.length > MAX_LISTADAS) lista.push(`• e mais ${g.caminhos.length - MAX_LISTADAS}`);

  const texto =
    `Mover TODAS as ${g.caminhos.length} cópias de “${nome}” para a lixeira?\n\n` +
    `Nenhuma cópia vai sobrar${ocultas ? " (fora das pastas excluídas)" : ""}:\n\n` +
    `${lista.join("\n")}\n\n` +
    (ocultas
      ? `Há mais ${plural(ocultas, "cópia", "cópias")} em pastas excluídas da análise; ` +
        `${ocultas === 1 ? "ela não será afetada" : "elas não serão afetadas"}.\n\n`
      : "") +
    "Os arquivos podem ser restaurados pela lixeira do sistema.";

  const confirmado = await ask(texto, {
    title: "Mover o grupo inteiro para a lixeira",
    kind: "warning",
    okLabel: "Mover todas para a lixeira",
    cancelLabel: "Cancelar",
  });
  if (!confirmado) return;

  await ocupado(async () => {
    await invoke("mover_para_lixeira", { caminhos: g.caminhos });
    removerDoResultado(g.caminhos);
    renderizarArvore();
    atualizarDuplicados();
  });
}

// ---------- foco em uma pasta ----------

/** O grupo tem cópia dentro da pasta em foco E fora dela? */
const gruposDoFoco = (g) => g.caminhos.some(noFoco) && g.caminhos.some((c) => !noFoco(c));
/** Todas as cópias do grupo estão dentro da pasta em foco (repetidos internos). */
const grupoInterno = (g) => pastaFoco !== null && g.caminhos.every(noFoco);

/** Nos repetidos internos, marca todos menos o primeiro de cada grupo. */
function marcarInternosDoFoco() {
  for (const g of visiveis.filter(grupoInterno)) {
    g.caminhos.forEach((c, i) => (i === 0 ? marcados.delete(c) : marcados.add(c)));
  }
  renderizarDuplicados();
}

function focarPasta(pasta) {
  pastaFoco = pastaFoco === pasta ? null : pasta; // clicar de novo sai do foco
  if (pastaFoco) visao = "arquivos"; // o foco vale para a lista de arquivos
  sincronizarFocoNaArvore();
  renderizarDuplicados();
  $("#dup-lista").scrollTop = 0;
}

function sairDoFoco() {
  if (pastaFoco === null) return;
  pastaFoco = null;
  sincronizarFocoNaArvore();
  renderizarDuplicados();
}

function sincronizarFocoNaArvore() {
  document.querySelectorAll("#dup-arvore .pasta-linha").forEach((linha) => {
    const ativa = linha.dataset.pasta === pastaFoco;
    linha.classList.toggle("foco", ativa);
    linha.querySelector(".focar")?.setAttribute("aria-pressed", String(ativa));
  });
}

/**
 * Marca um lado de cada grupo em foco e desmarca o outro, para nunca ficarem
 * todas as cópias de um grupo marcadas.
 */
function marcarLadoDoFoco(dentro) {
  for (const g of visiveis.filter(gruposDoFoco)) {
    for (const c of g.caminhos) {
      if (noFoco(c) === dentro) marcados.add(c);
      else marcados.delete(c);
    }
  }
  renderizarDuplicados();
}

function renderizarBarraFoco() {
  const barraFoco = $("#dup-foco");
  if (!pastaFoco || visao !== "arquivos") {
    barraFoco.hidden = true;
    return;
  }
  const grupos = visiveis.filter(gruposDoFoco);
  const dentro = grupos.flatMap((g) => g.caminhos.filter(noFoco).map(() => g.tamanho));
  const fora = grupos.reduce((n, g) => n + g.caminhos.filter((c) => !noFoco(c)).length, 0);
  const bytesDentro = dentro.reduce((a, b) => a + b, 0);
  const internos = visiveis.filter(grupoInterno);
  const arquivosInternos = internos.reduce((n, g) => n + g.caminhos.length, 0);
  const sobrasInternas = arquivosInternos - internos.length; // tudo menos 1 de cada grupo
  barraFoco.hidden = false;
  barraFoco.replaceChildren(
    el(
      "div",
      { className: "foco-texto" },
      el("span", { className: "foco-rotulo", textContent: "Pasta em foco" }),
      el("strong", { className: "caminho", textContent: pastaFoco, title: pastaFoco }),
      el("span", {
        className: "config-ajuda",
        textContent:
          `${plural(dentro.length + arquivosInternos, "arquivo repetido", "arquivos repetidos")} nesta pasta: ` +
          `${dentro.length} com cópia fora dela (${formatarBytes(bytesDentro)}, ` +
          `${plural(fora, "cópia fora", "cópias fora")}) · ${arquivosInternos} repetidos só aqui dentro`,
      }),
    ),
    el(
      "div",
      { className: "foco-acoes" },
      el("button", {
        className: "botao-pequeno",
        textContent: `Marcar os ${dentro.length} desta pasta`,
        title: "Marca as cópias que estão DENTRO da pasta em foco (e desmarca as de fora)",
        disabled: dentro.length === 0,
        onclick: () => marcarLadoDoFoco(true),
      }),
      el("button", {
        className: "botao-pequeno",
        textContent: `Marcar as ${fora} cópias de fora`,
        title: "Marca as cópias que estão FORA da pasta em foco (e desmarca as de dentro)",
        disabled: fora === 0,
        onclick: () => marcarLadoDoFoco(false),
      }),
      el("button", {
        className: "botao-pequeno",
        textContent: `Marcar ${sobrasInternas} repetidos internos`,
        title: "Nos grupos repetidos só dentro desta pasta, marca todos menos o primeiro de cada grupo",
        disabled: sobrasInternas === 0,
        onclick: marcarInternosDoFoco,
      }),
      el("button", {
        className: "icone",
        textContent: "✕",
        title: "Sair do foco",
        ariaLabel: "Sair do foco",
        onclick: sairDoFoco,
      }),
    ),
  );
}

/** Linha com caixa de marcar + caminho + botão de mostrar no gerenciador. */
function linhaMarcavel(caminho, grupo, conjunto) {
  return el(
    "div",
    { className: conjunto === marcados && noFoco(caminho) ? "arquivo no-foco" : "arquivo" },
    el("input", {
      type: "checkbox",
      checked: conjunto.has(caminho),
      dataset: { grupo, caminho },
      onchange: (e) => (e.target.checked ? conjunto.add(caminho) : conjunto.delete(caminho)),
    }),
    el("span", { className: "caminho", textContent: caminho, title: caminho }),
    botaoMostrar(caminho),
  );
}

function grupoDePastas(g, i) {
  const arquivos = `${g.arquivos} arquivo${g.arquivos === 1 ? "" : "s"}`;
  return el(
    "details",
    { className: "grupo", open: i < 50 },
    el(
      "summary",
      {},
      el("strong", { textContent: `${g.caminhos.length} pastas iguais` }),
      ` · ${arquivos}, ${formatarBytes(g.tamanho)} cada`,
    ),
    ...g.caminhos.map((caminho) => linhaMarcavel(caminho, i, pastasMarcadas)),
  );
}

/** Percentual sem arredondar para cima (99,96% não vira "100%"). */
const formatarPct = (v) => (Math.floor(v * 10) / 10).toLocaleString("pt-BR", { maximumFractionDigits: 1 });

/** Linha "A  /caminho  10 arquivos · 1 GB  📂" dos cartões de pares de pastas. */
function linhaDePasta(rotulo, pasta) {
  return el(
    "div",
    { className: "arquivo" },
    el("span", { className: "lado", textContent: rotulo }),
    el("span", { className: "caminho", textContent: pasta.caminho, title: pasta.caminho }),
    el("span", {
      className: "meta",
      textContent: `${plural(pasta.arquivos, "arquivo", "arquivos")} · ${formatarBytes(pasta.tamanho)}`,
    }),
    botaoMostrar(pasta.caminho),
  );
}

function botaoVerDiferencas(a, b) {
  return el(
    "div",
    { className: "acoes-par" },
    el("button", {
      className: "botao-pequeno",
      textContent: "Ver diferenças",
      title: "Abre a aba Comparar pastas com estas duas pastas",
      onclick: () => verDiferencas({ a, b }),
    }),
  );
}

function cartaoParecidas(p, i) {
  const selo = p.aEmB && p.bEmA
    ? "mesmo conteúdo, com repetições diferentes"
    : p.aEmB
      ? "A está toda em B"
      : p.bEmA
        ? "B está toda em A"
        : null;
  return el(
    "details",
    { className: "grupo", open: i < 50 },
    el(
      "summary",
      {},
      el("strong", { textContent: `${formatarPct(p.similaridade * 100)}% parecidas` }),
      ` · ${p.emComum} arquivos em comum`,
      ...(selo ? [el("span", { className: "selo", textContent: selo })] : []),
    ),
    linhaDePasta("A", p.a),
    linhaDePasta("B", p.b),
    botaoVerDiferencas(p.a, p.b),
  );
}

/** A = a pasta contida, B = a que contém (assim "Mover A para a lixeira" é o caso seguro). */
function cartaoContida(p, i) {
  return el(
    "details",
    { className: "grupo", open: i < 50 },
    el(
      "summary",
      {},
      el("strong", { textContent: "A está toda em B" }),
      ` · ${plural(p.contida.arquivos, "arquivo", "arquivos")} de A, todos presentes em B`,
    ),
    linhaDePasta("A", p.contida),
    linhaDePasta("B", p.contem),
    botaoVerDiferencas(p.contida, p.contem),
  );
}

function verDiferencas(p) {
  $("#cmp-a").value = p.a.caminho;
  $("#cmp-b").value = p.b.caminho;
  document.querySelector('.aba[data-painel="painel-comparar"]').click();
  $("#cmp-comparar").click();
}

/**
 * Nas visões "parecidas" e "contidas" não há o que marcar nem apagar por aqui:
 * não são cópias exatas. A ação fica na aba Comparar pastas ("Ver diferenças").
 */
function sincronizarAcoes() {
  const parecidas = visao === "parecidas" || visao === "contidas";
  if (emAndamento) return; // `ocupado` reativa os botões ao terminar
  for (const id of ["#dup-marcar", "#dup-desmarcar", "#dup-lixeira"]) {
    const b = $(id);
    b.disabled = parecidas;
    b.title = parecidas
      ? "Estas pastas não são cópias exatas. Use “Ver diferenças” antes de apagar algo."
      : "";
  }
}

async function buscarParecidas() {
  const r = await invoke("pastas_parecidas", { minimo: similaridadeMinima });
  pares = r.pares;
  totalPares = r.total;
}

async function buscarContidas() {
  const r = await invoke("pastas_contidas");
  contidas = r.pares;
  totalContidas = r.total;
}

// ---------- configurações ----------
const dialogoConfig = $("#config");

$("#abrir-config").addEventListener("click", () => {
  $("#cfg-similaridade").value = similaridadeMinima;
  $("#cfg-usar-cache").checked = usarCacheConfig;
  $("#cfg-similaridade-erro").hidden = true;
  $("#cfg-similaridade").removeAttribute("aria-invalid");
  atualizarInfoCache();
  dialogoConfig.showModal();
  $("#cfg-similaridade").focus();
});

// ✕ e Cancelar só fecham (Esc também, nativo do <dialog>). Salvar é o único
// botão de envio, então Enter dentro do formulário salva.
dialogoConfig
  .querySelectorAll("[data-fechar]")
  .forEach((b) => b.addEventListener("click", () => dialogoConfig.close("cancelar")));

$("#config-form").addEventListener("submit", async (e) => {

  const valor = Number($("#cfg-similaridade").value.replace(",", "."));
  if (!similaridadeValida(valor)) {
    e.preventDefault(); // mantém a janela aberta e mostra o erro no campo
    $("#cfg-similaridade-erro").hidden = false;
    $("#cfg-similaridade").setAttribute("aria-invalid", "true");
    $("#cfg-similaridade").focus();
    return;
  }

  usarCacheConfig = $("#cfg-usar-cache").checked;
  localStorage.setItem(CHAVE_USAR_CACHE, String(usarCacheConfig));

  const mudou = valor !== similaridadeMinima;
  similaridadeMinima = valor;
  localStorage.setItem(CHAVE_SIMILARIDADE, String(valor));
  if (mudou && raizAnalisada) {
    // Recalcula só em memória (o Rust guarda o índice da última análise).
    await ocupado(async () => {
      await buscarParecidas();
      atualizarDuplicados();
    });
  }
});

document.querySelectorAll("[data-visao]").forEach((b) =>
  b.addEventListener("click", () => {
    visao = b.dataset.visao;
    renderizarDuplicados();
    $("#dup-lista").scrollTop = 0;
  }),
);

// ---------- árvore de pastas (filtro) ----------

/** Árvore das subpastas da raiz que contêm arquivos duplicados. */
function montarArvore() {
  const sep = separador();
  const base = comSeparador(raizAnalisada);
  const raiz = { filhos: new Map() };
  for (const g of grupos) {
    for (const c of g.caminhos) {
      if (!c.startsWith(base)) continue;
      const pastas = c.slice(base.length).split(sep).slice(0, -1); // sem o nome do arquivo
      let no = raiz;
      let caminho = base;
      for (const nome of pastas) {
        caminho += nome + sep;
        if (!no.filhos.has(nome)) no.filhos.set(nome, { caminho, filhos: new Map(), total: 0 });
        no = no.filhos.get(nome);
        no.total++;
      }
    }
  }
  return raiz;
}

/**
 * Mostra o cursor de espera enquanto `trabalho` (síncrono) roda. Antes espera
 * um quadro de tela: sem isso o navegador não chega a desenhar o cursor, porque
 * a filtragem trava a thread até terminar.
 */
async function comCursorDeEspera(trabalho) {
  const raiz = document.documentElement;
  raiz.classList.add("carregando");
  try {
    await new Promise((pronto) => requestAnimationFrame(() => setTimeout(pronto, 0)));
    trabalho();
  } finally {
    raiz.classList.remove("carregando");
  }
}

// Ícone "scan-search" do Lucide (licença ISC). String fixa, sem dados do usuário.
const ICONE_FOCO =
  '<svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" ' +
  'stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M3 7V5a2 2 0 0 1 2-2h2"/>' +
  '<path d="M17 3h2a2 2 0 0 1 2 2v2"/><path d="M21 17v2a2 2 0 0 1-2 2h-2"/><path d="M7 21H5a2 2 0 0 1-2-2v-2"/>' +
  '<circle cx="12" cy="12" r="3"/><path d="m16 16-1.9-1.9"/></svg>';

function botaoFoco(nome, caminho) {
  const b = el("button", {
    type: "button",
    className: "focar",
    title: "Ver os arquivos desta pasta que têm cópia em outro lugar",
    ariaLabel: `Focar em ${nome}`,
    onclick: () => focarPasta(caminho),
  });
  b.innerHTML = ICONE_FOCO;
  b.setAttribute("aria-pressed", String(caminho === pastaFoco));
  return b;
}

const RECUO_POR_NIVEL = 20; // px, como em VS Code / Finder

function noDaArvore(nome, no, nivel = 0) {
  const caixa = el("input", {
    type: "checkbox",
    checked: !pastasExcluidas.has(no.caminho),
    title: "Desmarque para tirar esta pasta da análise",
  });
  const temFilhos = no.filhos.size > 0;
  const aberta = temFilhos && pastasAbertas.has(no.caminho);

  // Alvos separados: a seta só abre/fecha; o <label> (caixa + nome) só marca/desmarca.
  const seta = temFilhos
    ? el("button", {
        type: "button",
        className: "seta",
        title: aberta ? "Recolher" : "Expandir",
        ariaLabel: `Expandir ou recolher ${nome}`,
        ariaExpanded: String(aberta),
      })
    : el("span", { className: "seta vazia" });

  const linha = el(
    "div",
    { className: "pasta-linha" },
    seta,
    el(
      "label",
      { className: "pasta-rotulo", title: no.caminho },
      caixa,
      el("span", { className: "pasta-nome", textContent: nome }),
    ),
    botaoFoco(nome, no.caminho),
    el("span", { className: "contador", textContent: no.total, title: "arquivos duplicados nesta pasta" }),
  );
  linha.dataset.pasta = no.caminho;
  linha.classList.toggle("foco", no.caminho === pastaFoco);
  linha.style.paddingLeft = `${nivel * RECUO_POR_NIVEL + 4}px`;

  const filhos = el(
    "div",
    { className: "pasta-filhos", role: "group", hidden: !aberta },
    ...[...no.filhos]
      .sort(([a], [b]) => a.localeCompare(b, "pt-BR", { numeric: true }))
      .map(([n, f]) => noDaArvore(n, f, nivel + 1)),
  );

  const elemento = el("div", { className: "pasta", role: "treeitem" }, linha, ...(temFilhos ? [filhos] : []));
  elemento.classList.toggle("aberta", aberta);
  elemento.classList.toggle("excluida", !caixa.checked);

  if (temFilhos) {
    seta.addEventListener("click", () => {
      const abrir = filhos.hidden;
      filhos.hidden = !abrir;
      elemento.classList.toggle("aberta", abrir);
      seta.ariaExpanded = String(abrir);
      seta.title = abrir ? "Recolher" : "Expandir";
      if (abrir) pastasAbertas.add(no.caminho);
      else pastasAbertas.delete(no.caminho);
    });
  }

  caixa.addEventListener("change", async () => {
    if (!caixa.checked) {
      const naPasta = marcadosNaPasta(no.caminho);
      if (naPasta.length) {
        const exemplos = naPasta.slice(0, 5).map((c) => `• ${c.slice(no.caminho.length)}`);
        if (naPasta.length > 5) exemplos.push(`• e mais ${naPasta.length - 5}`);
        const continuar = await ask(
          `A pasta "${nome}" tem ${naPasta.length} arquivo(s) marcado(s):\n\n${exemplos.join("\n")}\n\n` +
            "Ao tirar a pasta da análise, esses arquivos serão desmarcados. " +
            "Os marcados em outras pastas continuam marcados.",
          { title: "Arquivos marcados nesta pasta", kind: "warning", okLabel: "Tirar a pasta", cancelLabel: "Cancelar" },
        );
        if (!continuar) {
          caixa.checked = true;
          return;
        }
      }
    }
    if (caixa.checked) pastasExcluidas.delete(no.caminho);
    else pastasExcluidas.add(no.caminho);
    elemento.classList.toggle("excluida", !caixa.checked);
    await comCursorDeEspera(atualizarDuplicados);
  });
  return elemento;
}

function renderizarArvore() {
  const raiz = montarArvore();
  $("#dup-pastas").hidden = raiz.filhos.size === 0;
  $("#dup-arvore").replaceChildren(
    ...[...raiz.filhos]
      .sort(([a], [b]) => a.localeCompare(b, "pt-BR", { numeric: true }))
      .map(([nome, no]) => noDaArvore(nome, no, 0)),
  );
}

$("#dup-incluir-todas").addEventListener("click", () =>
  comCursorDeEspera(() => {
    pastasExcluidas.clear();
    renderizarArvore();
    atualizarDuplicados();
  }),
);

// Refaz a análise da mesma pasta: pega arquivos apagados/movidos por fora do
// programa. Com o cache ligado, só o que mudou é lido do disco.
$("#dup-atualizar").addEventListener("click", () => raizAnalisada && analisar(raizAnalisada));

// ---------- análise e ações ----------

function analisar(pasta) {
  return ocupado(async () => {
    const r = await invoke("buscar_duplicados", { pasta, usarCache: usarCache() });
    // Reanalisar a mesma pasta mantém exclusões e pastas abertas; outra pasta começa do zero.
    if (pasta !== raizAnalisada) {
      pastasExcluidas.clear();
      pastasAbertas.clear();
      marcados.clear();
      pastasMarcadas.clear();
      pastaFoco = null;
    }
    raizAnalisada = pasta;
    grupos = r.grupos;
    gruposPastas = r.pastas;
    await buscarParecidas();
    await buscarContidas();
    totalAnalisado = r.totalArquivos;
    ultimaContagem = r.hashes;
    renderizarArvore();
    atualizarDuplicados();
  });
}

$("#dup-analisar").addEventListener("click", () => {
  const pasta = $("#dup-pasta").value;
  if (!pasta) return message("Escolha uma pasta primeiro.", { kind: "info" });
  return analisar(pasta);
});

const caixas = () => [...$("#dup-lista").querySelectorAll("input[type=checkbox]")];

/** O que as ações da barra afetam, conforme a visão ativa. */
function alvoDaVisao() {
  return visao === "pastas"
    ? { grupos: visiveisPastas, marcadas: pastasMarcadas, item: "pasta(s)" }
    : { grupos: visiveis, marcadas: marcados, item: "arquivo(s)" };
}

$("#dup-marcar").addEventListener("click", () => {
  const alvo = alvoDaVisao();
  caixas().forEach((c) => {
    const primeiro = alvo.grupos[c.dataset.grupo].caminhos[0];
    c.checked = c.dataset.caminho !== primeiro;
    if (c.checked) alvo.marcadas.add(c.dataset.caminho);
    else alvo.marcadas.delete(c.dataset.caminho);
  });
});

$("#dup-desmarcar").addEventListener("click", () => {
  alvoDaVisao().marcadas.clear();
  caixas().forEach((c) => (c.checked = false));
});

/**
 * Atualiza o resultado depois de mover itens para a lixeira, sem reanalisar.
 * Apagar uma pasta tira os arquivos dela; apagar um arquivo desfaz a
 * igualdade das pastas que o continham.
 */
function removerDoResultado(caminhos) {
  const removidos = new Set(caminhos);
  const prefixos = caminhos.map(comSeparador);
  const sumiu = (c) => removidos.has(c) || prefixos.some((p) => c.startsWith(p));
  const contemRemovido = (pasta) => {
    const p = comSeparador(pasta);
    return caminhos.some((c) => c.startsWith(p));
  };

  grupos = grupos
    .map((g) => ({ ...g, caminhos: g.caminhos.filter((c) => !sumiu(c)) }))
    .filter((g) => g.caminhos.length > 1);
  gruposPastas = gruposPastas
    .map((g) => ({ ...g, caminhos: g.caminhos.filter((c) => !sumiu(c) && !contemRemovido(c)) }))
    .filter((g) => g.caminhos.length > 1);
  for (const c of [...marcados]) if (sumiu(c)) marcados.delete(c);
  for (const c of [...pastasMarcadas]) if (sumiu(c) || contemRemovido(c)) pastasMarcadas.delete(c);
  // A similaridade de uma pasta que perdeu arquivos mudou: o par sai até a próxima análise.
  pares = pares.filter((p) => ![p.a.caminho, p.b.caminho].some((c) => sumiu(c) || contemRemovido(c)));
  contidas = contidas.filter(
    (p) => ![p.contida.caminho, p.contem.caminho].some((c) => sumiu(c) || contemRemovido(c)),
  );
}

$("#dup-lixeira").addEventListener("click", async () => {
  const alvo = alvoDaVisao();
  const marcadas = caixas().filter((c) => c.checked);
  if (marcadas.length === 0) {
    return message(`Nenhum(a) ${alvo.item} marcado(a). Marque o que quer mover para a lixeira.`, {
      title: "Nada selecionado",
      kind: "info",
    });
  }

  // Proteção: nunca deixar um grupo sem nenhuma cópia visível. (Cópias em
  // pastas excluídas não contam: a pasta pode ser apagada ou movida depois.)
  const porGrupo = new Map();
  marcadas.forEach((c) => porGrupo.set(c.dataset.grupo, (porGrupo.get(c.dataset.grupo) ?? 0) + 1));
  const semCopia = [...porGrupo].filter(([g, n]) => n >= alvo.grupos[g].caminhos.length);
  if (semCopia.length) {
    return message(
      `Em ${semCopia.length} grupo(s) todas as cópias estão marcadas. Deixe pelo menos uma em cada grupo.`,
      { title: "Atenção", kind: "warning" },
    );
  }

  const aviso =
    visao === "pastas"
      ? `Mover ${marcadas.length} pasta(s) para a lixeira, com tudo o que há dentro delas?`
      : `Mover ${marcadas.length} arquivo(s) para a lixeira?`;
  const confirmado = await ask(aviso, { title: "Confirmar", kind: "warning" });
  if (!confirmado) return;

  const caminhos = marcadas.map((c) => c.dataset.caminho);
  await ocupado(async () => {
    await invoke("mover_para_lixeira", { caminhos });
    removerDoResultado(caminhos);
    renderizarArvore();
    atualizarDuplicados();
  });
});

// ---------- comparação ----------
function listaDeArquivos(titulo, caminhos) {
  return el(
    "details",
    { className: "grupo" },
    el("summary", { textContent: `${titulo} (${caminhos.length})` }),
    ...caminhos.map((c) =>
      el("div", { className: "arquivo" }, el("span", { className: "caminho", textContent: c, title: c }), botaoMostrar(c)),
    ),
  );
}

/** Última comparação: as ações usam ESTAS pastas, mesmo que os campos mudem depois. */
let comparada = null;

const semBarraFinal = (p) => p.replace(/[\\/]+$/, "");
/** `filho` é `pai` ou está dentro dele? */
const dentroDe = (filho, pai) => {
  const [f, p] = [semBarraFinal(filho), semBarraFinal(pai)];
  return f === p || f.startsWith(p + "/") || f.startsWith(p + "\\");
};
const plural = (n, um, varios) => `${n.toLocaleString("pt-BR")} ${n === 1 ? um : varios}`;

$("#cmp-comparar").addEventListener("click", () => {
  const pastaA = $("#cmp-a").value;
  const pastaB = $("#cmp-b").value;
  if (!pastaA || !pastaB) return message("Escolha as duas pastas.", { kind: "info" });
  return ocupado(async () => {
    const r = await invoke("comparar_pastas", { pastaA, pastaB, usarCache: usarCache() });
    comparada = { pastaA, pastaB, r };
    renderizarComparacao();
  });
});

function renderizarComparacao() {
  const { pastaA, pastaB, r } = comparada;
  const copias = r.somenteA.length === 0 && r.somenteB.length === 0;
  $("#cmp-resultado").replaceChildren(
    el("p", {
      className: `veredito ${copias ? "ok" : "diferente"}`,
      textContent: copias
        ? "As pastas são cópias uma da outra (mesmo conteúdo)."
        : "As pastas NÃO são cópias idênticas.",
    }),
    el(
      "ul",
      { className: "resumo" },
      el("li", { textContent: `A: ${r.totalA} arquivos, ${formatarBytes(r.bytesA)}` }),
      el("li", { textContent: `B: ${r.totalB} arquivos, ${formatarBytes(r.bytesB)}` }),
      el("li", { textContent: `Conteúdo presente nos dois lados: ${r.identicosA} em A, ${r.identicosB} em B` }),
      el("li", { textContent: textoHashes(r.hashes) }),
    ),
    acoesDaComparacao(pastaA, pastaB, r),
    ...(r.somenteA.length ? [listaDeArquivos("Somente em A", r.somenteA)] : []),
    ...(r.somenteB.length ? [listaDeArquivos("Somente em B", r.somenteB)] : []),
  );
}

function acoesDaComparacao(pastaA, pastaB, r) {
  if (dentroDe(pastaA, pastaB) || dentroDe(pastaB, pastaA)) {
    return el("p", {
      className: "cmp-aviso",
      textContent: "Uma pasta está dentro da outra (ou são a mesma): não há ações seguras para oferecer.",
    });
  }
  const botao = (texto, classe, titulo, acao) =>
    el("button", { textContent: texto, className: classe, title: titulo, onclick: acao });

  const secoes = [
    el(
      "div",
      { className: "cmp-grupo-acoes" },
      el("h3", { textContent: "Apagar uma das pastas" }),
      el(
        "div",
        { className: "cmp-botoes" },
        botao("Mover A para a lixeira", "perigo", pastaA, () => descartar("A", pastaA, r.somenteA)),
        botao("Mover B para a lixeira", "perigo", pastaB, () => descartar("B", pastaB, r.somenteB)),
      ),
    ),
  ];

  // Juntar só faz sentido quando um lado tem algo que o outro não tem.
  const juntar = [];
  if (r.somenteB.length) {
    juntar.push(
      botao(
        `Mover arquivos diferentes de B para A e mover B para a lixeira (${plural(r.somenteB.length, "arquivo", "arquivos")})`,
        "",
        `Move para A o que só existe em B, mantendo as subpastas, e depois manda B para a lixeira`,
        () => juntarPastas("B", pastaB, "A", pastaA, r.somenteB.length),
      ),
    );
  }
  if (r.somenteA.length) {
    juntar.push(
      botao(
        `Mover arquivos diferentes de A para B e mover A para a lixeira (${plural(r.somenteA.length, "arquivo", "arquivos")})`,
        "",
        `Move para B o que só existe em A, mantendo as subpastas, e depois manda A para a lixeira`,
        () => juntarPastas("A", pastaA, "B", pastaB, r.somenteA.length),
      ),
    );
  }
  if (juntar.length) {
    secoes.push(
      el(
        "div",
        { className: "cmp-grupo-acoes" },
        el("h3", { textContent: "Juntar as pastas" }),
        el("div", { className: "cmp-botoes vertical" }, ...juntar),
        el("p", {
          className: "config-ajuda",
          textContent:
            "Os arquivos mantêm as subpastas. Se já existir um arquivo com o mesmo nome no destino, " +
            "o que chega ganha “(2)” no nome; nada é sobrescrito. A pasta de origem só vai para a " +
            "lixeira depois de o programa conferir que todo o conteúdo dela está no destino.",
        }),
      ),
    );
  }
  secoes.push(
    el(
      "div",
      { className: "cmp-grupo-acoes" },
      el("h3", { textContent: "Unir em uma nova pasta" }),
      el(
        "div",
        { className: "cmp-botoes vertical" },
        botao(
          "Unir A e B numa nova pasta e mover as duas para a lixeira…",
          "",
          "Escolha onde criar a nova pasta e o nome dela",
          () => abrirDialogoUnir(pastaA, pastaB),
        ),
      ),
      el("p", {
        className: "config-ajuda",
        textContent:
          "A nova pasta recebe tudo de A e, de B, só o que ainda não estiver nela (por conteúdo). " +
          "Os arquivos são movidos, não copiados: não precisa de espaço extra em disco. A e B só vão " +
          "para a lixeira depois de o programa conferir que todo o conteúdo delas está na nova pasta.",
      }),
    ),
  );
  return el("section", { className: "cmp-acoes" }, ...secoes);
}

// ---------- unir em uma nova pasta ----------
const dialogoUnir = $("#dialogo-unir");
let unirPendente = null; // { pastaA, pastaB } enquanto a janela está aberta

const pastaMae = (p) => {
  const sem = semBarraFinal(p);
  const mae = sem.replace(/[\\/][^\\/]*$/, "");
  return mae === "" ? sem.slice(0, 1) : mae; // "/foto" → "/"
};
const nomeDaPasta = (p) => semBarraFinal(p).split(/[\\/]/).pop();
const juntarCaminho = (pasta, nome) => {
  const sep = pasta.includes("\\") && !pasta.includes("/") ? "\\" : "/";
  return pasta.endsWith(sep) ? pasta + nome : pasta + sep + nome;
};

/** Mensagem de erro para o nome, ou null se estiver ok. */
function erroNoNome(nome) {
  if (!nome) return "Digite um nome para a nova pasta.";
  if (/[\\/]/.test(nome)) return "O nome não pode ter “/” nem “\\”.";
  if (nome === "." || nome === "..") return "Nome inválido.";
  return null;
}

function atualizarPreviaUnir() {
  const nome = $("#unir-nome").value.trim();
  const erro = erroNoNome(nome);
  $("#unir-previa").textContent = erro ? "" : juntarCaminho($("#unir-local").value, nome);
  return erro;
}

function abrirDialogoUnir(pastaA, pastaB) {
  unirPendente = { pastaA, pastaB };
  $("#unir-a").textContent = pastaA;
  $("#unir-b").textContent = pastaB;
  $("#unir-local").value = pastaMae(pastaA);
  $("#unir-nome").value = `${nomeDaPasta(pastaA)} (unida)`;
  $("#unir-erro").hidden = true;
  atualizarPreviaUnir();
  dialogoUnir.showModal();
  $("#unir-nome").select();
}

$("#unir-nome").addEventListener("input", () => {
  $("#unir-erro").hidden = true;
  atualizarPreviaUnir();
});

$("#unir-escolher").addEventListener("click", async () => {
  const pasta = await open({ directory: true, multiple: false, defaultPath: $("#unir-local").value });
  if (pasta) {
    $("#unir-local").value = pasta;
    atualizarPreviaUnir();
  }
});

dialogoUnir
  .querySelectorAll("[data-fechar]")
  .forEach((b) => b.addEventListener("click", () => dialogoUnir.close("cancelar")));

$("#unir-form").addEventListener("submit", async (e) => {
  const erro = atualizarPreviaUnir();
  if (erro) {
    e.preventDefault(); // mantém a janela aberta
    $("#unir-erro").textContent = erro;
    $("#unir-erro").hidden = false;
    $("#unir-nome").focus();
    return;
  }
  const nova = $("#unir-previa").textContent;
  const { pastaA, pastaB } = unirPendente;
  await ocupado(async () => {
    const r = await invoke("unir_pastas", { pastaA, pastaB, nova, usarCache: usarCache() });
    depoisDeAlterar([pastaA, pastaB, r.nova]);
    const renomeados = r.renomeados
      ? ` ${plural(r.renomeados, "arquivo foi renomeado", "arquivos foram renomeados")} por já existir um com o mesmo nome.`
      : "";
    mostrarConclusao(
      `Pasta criada: ${r.nova}. Recebeu ${plural(r.deA, "arquivo", "arquivos")} de A e ` +
        `${plural(r.deB, "arquivo", "arquivos")} de B.${renomeados} A e B foram para a lixeira.`,
      r.nova,
    );
  });
});

async function descartar(letra, pasta, exclusivos) {
  const outra = letra === "A" ? "B" : "A";
  const texto = exclusivos.length
    ? `${letra} tem ${plural(exclusivos.length, "arquivo que não existe", "arquivos que não existem")} em ${outra}. ` +
      `${exclusivos.length === 1 ? "Ele também irá" : "Eles também irão"} para a lixeira.\n\n` +
      `Mover ${letra} para a lixeira mesmo assim?\n\n${pasta}`
    : `Todo o conteúdo de ${letra} existe em ${outra}.\n\nMover ${letra} para a lixeira?\n\n${pasta}`;
  const ok = await ask(texto, {
    title: `Mover ${letra} para a lixeira`,
    kind: "warning",
    okLabel: "Mover para a lixeira",
    cancelLabel: "Cancelar",
  });
  if (!ok) return;
  await ocupado(async () => {
    await invoke("mover_para_lixeira", { caminhos: [pasta] });
    depoisDeAlterar([pasta]);
    mostrarConclusao(`${letra} foi para a lixeira.`, pasta);
  });
}

async function juntarPastas(letraOrigem, origem, letraDestino, destino, quantos) {
  const ok = await ask(
    `Mover ${plural(quantos, "arquivo", "arquivos")} que só ${quantos === 1 ? "existe" : "existem"} em ` +
      `${letraOrigem} para dentro de ${letraDestino} e depois mover ${letraOrigem} para a lixeira?\n\n` +
      `${letraOrigem}: ${origem}\n${letraDestino}: ${destino}\n\n` +
      `Antes de apagar, o programa confere que todo o conteúdo de ${letraOrigem} está em ${letraDestino}.`,
    { title: "Juntar as pastas", kind: "warning", okLabel: "Juntar", cancelLabel: "Cancelar" },
  );
  if (!ok) return;
  await ocupado(async () => {
    const r = await invoke("mesclar_pastas", { origem, destino, usarCache: usarCache() });
    depoisDeAlterar([origem, ...r.novosCaminhos]);
    const renomeados = r.renomeados
      ? ` (${plural(r.renomeados, "renomeado", "renomeados")} por já existir um arquivo com o mesmo nome)`
      : "";
    mostrarConclusao(
      `${plural(r.movidos, "arquivo movido", "arquivos movidos")} de ${letraOrigem} para ${letraDestino}` +
        `${renomeados}. ${letraOrigem} foi para a lixeira.`,
      destino,
      r.novosCaminhos,
    );
  });
}

/** Mantém a aba de análise coerente sem reanalisar (o mesmo que a lixeira de lá faz). */
function depoisDeAlterar(caminhos) {
  if (!raizAnalisada) return;
  removerDoResultado(caminhos);
  renderizarArvore();
  atualizarDuplicados();
}

function mostrarConclusao(texto, pastaParaMostrar, novosCaminhos = []) {
  comparada = null;
  $("#cmp-resultado").replaceChildren(
    el("p", { className: "veredito ok", textContent: texto }),
    el(
      "div",
      { className: "linha" },
      el("button", {
        textContent: "Mostrar no gerenciador de arquivos",
        onclick: () => revealItemInDir(pastaParaMostrar),
      }),
    ),
    ...(novosCaminhos.length ? [listaDeArquivos("Arquivos movidos", novosCaminhos)] : []),
    ...(raizAnalisada
      ? [
          el("p", {
            className: "config-ajuda",
            textContent:
              "Os resultados da aba Análise de arquivos foram ajustados, mas arquivos movidos podem ter " +
              "criado novas duplicatas. Use ⟳ Atualizar lá para ter o quadro completo.",
          }),
        ]
      : []),
  );
}
