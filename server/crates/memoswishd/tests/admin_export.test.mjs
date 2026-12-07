import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { test } from "node:test";
import { runInNewContext } from "node:vm";

test("admin export reveals the exact DeckPack only on expansion and supports paste and file imports", async () => {
  const html = await readFile(new URL("../src/admin.html", import.meta.url), "utf8");
  const script = await readFile(new URL("../src/admin.js", import.meta.url), "utf8");
  const pack = JSON.parse(await readFile(new URL("../../../../protocol/fixtures/deck-pack-community.json", import.meta.url), "utf8"));
  pack.version = "1.2";
  pack.cards[0].attributes = {
    community_attribution: pack.community_notice.attribution,
    community_origin: pack.community_notice.origin,
    anki: { guid: "import metadata" },
    "system.requirements": "geometry",
    community_notes: { anki: "user field" },
    _private: true,
  };
  const original = Buffer.from(JSON.stringify(pack, null, 2) + "\n");
  const elements = new Map();
  const getElementById = (id) => {
    if (!elements.has(id)) {
      elements.set(id, {
        value: "", textContent: "", files: [], hidden: true, open: false, replaceChildren() {},
        addEventListener(event, listener) { this[event] = listener; },
      });
    }
    return elements.get(id);
  };
  const imports = [];
  let clipboard;
  const context = {
    document: { getElementById },
    window: { addEventListener() {} },
    navigator: { clipboard: { async writeText(raw) { clipboard = raw; } } },
    URL,
    fetch: async (path, options) => {
      if (path === "/v1/decks/copy/export") {
        assert.equal(options.headers.Authorization, "Bearer test-token");
        return new Response(original, { headers: { "Content-Type": "application/json" } });
      }
      if (path === "/v1/decks/import") {
        assert.equal(options.method, "POST");
        const body = Buffer.from(await new Response(options.body).arrayBuffer());
        const input = JSON.parse(body);
        if (!Object.hasOwn(input, "version")) return new Response("Missing DeckPack version", { status: 422 });
        imports.push(body);
        return Response.json({ id: "new-deck", card_count: 1 });
      }
      if (path === "/v1/server-info") return Response.json({ tts_engines: [] });
      if (path === "/v1/stats") return Response.json({ average_retrievability: 0 });
      assert.equal(path, "/v1/decks");
      return Response.json([]);
    },
  };
  getElementById("token-input").value = "test-token";
  runInNewContext(script, context);
  const exportPack = () => runInNewContext('exportDeck("copy")', context);
  const preview = getElementById("pack-preview");
  const rawPanel = getElementById("pack-raw-panel");
  const rawOutput = getElementById("pack-raw");
  const download = getElementById("pack-download");
  const textarea = getElementById("pack-json");
  const fileInput = getElementById("pack-file");
  const importButton = getElementById("import-button");
  const status = getElementById("pack-status");
  try {
    await exportPack();
    assert.equal(textarea.value, "");
    for (const { textContent, value } of elements.values()) {
      assert.doesNotMatch(textContent + value, /"(?:community_notice|community_attribution|community_origin|anki)":(?! "user field")/);
    }

    const disclosure = html.match(/<details id="pack-raw-panel" hidden>([\s\S]*?)<\/details>/)?.[1];
    assert.ok(disclosure);
    assert.match(disclosure, /<summary>Raw package for import\/backup \/ 原始数据包（导入或备份用）<\/summary>/);
    for (const id of ["pack-raw", "pack-copy", "pack-download"]) {
      assert.ok(disclosure.includes('id="' + id + '"'));
    }
    assert.equal(getElementById("pack-preview-panel").hidden, false);
    assert.equal(rawPanel.hidden, false);
    assert.equal(rawPanel.open, false);
    assert.equal(rawOutput.value, "");

    const filtered = JSON.parse(preview.textContent);
    assert.equal(filtered.community_notice, undefined);
    assert.equal(filtered.deck.title, pack.deck.title);
    assert.deepEqual(filtered.cards[0].attributes, {
      "system.requirements": "geometry",
      community_notes: { anki: "user field" },
      _private: true,
    });

    rawPanel.open = true;
    rawPanel.toggle();
    const downloaded = await fetch(download.href);
    const bytes = Buffer.from(await downloaded.arrayBuffer());
    assert.deepEqual(bytes, original);
    assert.deepEqual(Buffer.from(rawOutput.value), bytes);

    await getElementById("pack-copy").click();
    assert.deepEqual(Buffer.from(clipboard), bytes);
    textarea.value = clipboard;
    await importButton.click();
    assert.deepEqual(imports, [original]);

    textarea.value = preview.textContent;
    await importButton.click();
    assert.match(status.textContent, /Missing DeckPack version/);
    assert.deepEqual(imports, [original]);

    fileInput.files = [new Blob([bytes], { type: "application/json" })];
    await importButton.click();
    assert.deepEqual(imports, [original, original]);
    fileInput.files = [new Blob([preview.textContent], { type: "application/json" })];
    await importButton.click();
    assert.match(status.textContent, /Missing DeckPack version/);
    assert.deepEqual(imports, [original, original]);

    await exportPack();
    assert.equal(rawPanel.open, false);
    assert.equal(rawOutput.value, "");
    assert.equal(textarea.value, preview.textContent);

    rawPanel.open = true;
    rawPanel.toggle();
    rawPanel.open = false;
    rawPanel.toggle();
    assert.equal(rawOutput.value, "");
  } finally {
    if (download.href) URL.revokeObjectURL(download.href);
  }
});
