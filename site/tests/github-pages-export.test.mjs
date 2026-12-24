import assert from "node:assert/strict";
import { access, mkdtemp, readFile, readdir, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";

import {
  exportGitHubPages,
  rewritePageHtml,
} from "../scripts/export-github-pages.mjs";

const projectRoot = new URL("../", import.meta.url);

test("rewrites local site assets for the GitHub Pages project path", () => {
  const html = [
    '<link rel="stylesheet" href="/assets/site.css">',
    "<style>@font-face{src:url(/assets/font.woff2)}</style>",
    '<script src="/_next/static/chunks/site.js"></script>',
    "<style>@font-face{src:url(/private/build/site/.vinext/fonts/geist/font.woff2)}</style>",
    '<link rel="preload" href="https://cdn.example/.vinext/fonts/external.woff2">',
    '<link rel="icon" href="http://localhost/favicon.svg">',
    '<meta property="og:image" content="http://localhost/og.png">',
    '<a href="#how">Как работает</a>',
    '<a href="https://github.com/Torin2023/PTT2me">GitHub</a>',
  ].join("");

  const rewritten = rewritePageHtml(html, {
    basePath: "/PTT2me",
    origin: "https://torin2023.github.io",
  });

  assert.match(rewritten, /href="\/PTT2me\/assets\/site\.css"/);
  assert.match(rewritten, /url\(\/PTT2me\/assets\/font\.woff2\)/);
  assert.doesNotMatch(rewritten, /<script\b/i);
  assert.match(
    rewritten,
    /url\(\/PTT2me\/_next\/static\/_vinext_fonts\/geist\/font\.woff2\)/,
  );
  assert.doesNotMatch(rewritten, /\/private\/build\/site\/\.vinext\/fonts/);
  assert.match(
    rewritten,
    /href="https:\/\/cdn\.example\/\.vinext\/fonts\/external\.woff2"/,
  );
  assert.match(
    rewritten,
    /href="https:\/\/torin2023\.github\.io\/PTT2me\/favicon\.svg"/,
  );
  assert.match(
    rewritten,
    /content="https:\/\/torin2023\.github\.io\/PTT2me\/og\.png"/,
  );
  assert.match(rewritten, /href="#how"/);
  assert.match(
    rewritten,
    /href="https:\/\/github\.com\/Torin2023\/PTT2me"/,
  );
});

test("removes client JavaScript from the static GitHub Pages HTML", () => {
  const html = [
    '<link rel="stylesheet" href="/_next/static/css/site.css">',
    '<link rel="modulepreload" href="/_next/static/chunks/site.js">',
    '<link rel="preload" as="script" href="/_next/static/chunks/runtime.js">',
    '<script src="/_next/static/chunks/runtime.js" type="module"></script>',
    '<script>self.__next_f.push([1,"payload"])</script>',
    '<main><h1>Говорите — текст уже там.</h1></main>',
  ].join("");

  const rewritten = rewritePageHtml(html, {
    basePath: "/PTT2me",
    origin: "https://torin2023.github.io",
  });

  assert.doesNotMatch(rewritten, /<script\b/i);
  assert.doesNotMatch(rewritten, /rel="modulepreload"/i);
  assert.doesNotMatch(rewritten, /rel="preload"[^>]*as="script"/i);
  assert.match(
    rewritten,
    /href="\/PTT2me\/_next\/static\/css\/site\.css"/,
  );
  assert.match(rewritten, /<main><h1>Говорите — текст уже там\.<\/h1><\/main>/);
});

for (const [mode, opening, closing] of [
  ["streamed", '<div hidden id="S:0"><div hidden="">', "</div></div>"],
  ["inline Suspense", '<div hidden=""><!--$--><div hidden="">', "</div><!--/$--></div>"],
]) {
  test(`moves ${mode} metadata into head and removes its wrappers`, () => {
    const html = [
      "<!DOCTYPE html><html><head>",
      '<meta charSet="utf-8"/>',
      "</head><body><main>PTT2me</main>",
      '<div hidden=""><!--$?--><template id="B:0"></template><!--/$--></div>',
      opening,
      "<title>PTT2me — локальная диктовка для macOS</title>",
      '<meta name="description" content="Локальная диктовка.">',
      '<meta property="og:title" content="PTT2me">',
      '<meta name="twitter:card" content="summary_large_image">',
      '<link data-vinext-streamed-icon="/:test:0" rel="icon" href="/favicon.svg">',
      "<script>document.head.append(document.querySelector('link[rel=icon]'))</script>",
      closing,
      "</body></html>",
    ].join("");

    const rewritten = rewritePageHtml(html, {
      basePath: "/PTT2me",
      origin: "https://torin2023.github.io",
    });
    const head = rewritten.match(/<head>([\s\S]*?)<\/head>/i)?.[1] ?? "";

    assert.match(head, /<title>PTT2me — локальная диктовка для macOS<\/title>/);
    assert.match(head, /<meta name="description" content="Локальная диктовка\.">/);
    assert.match(head, /<meta property="og:title" content="PTT2me">/);
    assert.match(head, /<meta name="twitter:card" content="summary_large_image">/);
    assert.match(head, /<link rel="icon" href="\/PTT2me\/favicon\.svg">/);
    assert.doesNotMatch(rewritten, /\bid="S:\d+"/i);
    assert.doesNotMatch(rewritten, /\bid="B:\d+"/i);
    assert.doesNotMatch(rewritten, /data-vinext-streamed-icon/i);
    assert.doesNotMatch(rewritten, /<!--\$\??-->|<!--\/\$-->/);
  });
}

test("exports a deployable static site without the server bundle", async () => {
  const outputDirectory = await mkdtemp(join(tmpdir(), "ptt2me-pages-test-"));

  try {
    await exportGitHubPages({
      projectRoot,
      outputDirectory,
      basePath: "/PTT2me",
      origin: "https://torin2023.github.io",
    });

    const html = await readFile(join(outputDirectory, "index.html"), "utf8");
    const light = await readFile(join(outputDirectory, "new", "index.html"), "utf8");
    for (const page of [html, light]) {
      assert.match(page, /Preview 3\.1\.2/);
      assert.match(page, /\/PTT2me\/_next\/static\//);
      assert.doesNotMatch(page, /<script\b/i);
      assert.doesNotMatch(page, /rel="modulepreload"/i);
      assert.doesNotMatch(page, /rel="preload"[^>]*as="script"/i);
      assert.doesNotMatch(page, /http:\/\/localhost/);
      assert.doesNotMatch(page, /\/\.vinext\/fonts\//);
      assert.doesNotMatch(page, /\/(?:private|Users|home)\/[^"'()\s]+/);
      const head = page.match(/<head>([\s\S]*?)<\/head>/i)?.[1] ?? "";
      assert.match(head, /<title>PTT2me — локальная диктовка для macOS<\/title>/);
      assert.match(head, /<meta name="description"/);
      assert.match(head, /<meta property="og:title"/);
      assert.match(head, /<meta name="twitter:card"/);
      assert.match(head, /<meta property="og:image" content="https:\/\/torin2023\.github\.io\/PTT2me\/og\.png">/);
      assert.match(head, /<meta name="twitter:image" content="https:\/\/torin2023\.github\.io\/PTT2me\/og\.png">/);
      assert.match(head, /<link[^>]*rel="icon"/);
      assert.doesNotMatch(page, /\bid="S:\d+"/i);
      assert.doesNotMatch(page, /\bid="B:\d+"/i);
      assert.doesNotMatch(page, /data-vinext-streamed-icon/i);
      assert.match(page, /Справка….*Интернет не нужен/);
      assert.match(page, /Форматирование чисел и дат/);
      assert.match(page, /По умолчанию она выключена/);
      assert.match(page, /Дата: 23\.12\.2026/);
      const current = "https://github.com/Torin2023/PTT2me/releases/download/v3.1.2/PTT2me-3.1.2-full-macos-arm64.dmg";
      assert.deepEqual([...page.matchAll(/href="([^"]+\.dmg)"/g)].map((match) => match[1]), [current]);
      const install = page.match(/<section[^>]*id="install"[\s\S]*?<\/section>/)?.[0] ?? "";
      const guide = install.slice(install.indexOf('id="first-launch"'));
      assert.match(guide, /Файл „PTT2me“ не был открыт[\s\S]+«Готово»[\s\S]+«Всё равно открыть»[\s\S]+Открыть файл „PTT2me“[\s\S]+Touch ID/);
      assert.match(guide, /Добавьте PTT2me через кнопку «\+»[\s\S]*?«Программы»[\s\S]*?PTT2me[\s\S]*?«Открыть»[\s\S]*?«Перезапустить»/);
      for (const name of ["finder", "blocked", "security", "confirm", "access", "input-monitoring", "add-app", "input-enabled", "restart", "microphone", "ready"]) {
        const file = `assets/install/${name}.png`;
        assert.ok(guide.includes(`src="/PTT2me/${file}"`));
        assert.ok(guide.includes(`href="/PTT2me/${file}"`));
        assert.ok((await readFile(join(outputDirectory, file))).length > 0);
      }
      assert.match(install, /macOS 15 Sequoia или новее/);
      assert.doesNotMatch(page, /compatibility-(?:download|macos-13-14)|macOS\s+(?:13|14)\b|\b(?:1\.(?:x|0\.5|1\.[01])|2\.0\.[1-4])\b|с предыдущих версий/);
      assert.ok(install.includes(current), "the current download belongs to the installation section");
      assert.ok(install.indexOf("macOS заблокирует первую попытку запуска.") >= 0);
      assert.ok(install.indexOf("При дальнейшем использовании больше ничего настраивать не потребуется.") < install.indexOf(current));
      assert.match(install, /При дальнейшем использовании больше ничего настраивать не потребуется\./);
      assert.match(install, /После обновления macOS может попросить выдать разрешения заново\./);
      const copy = page.match(/<div class="hero-copy">([\s\S]*?)<div class="hero-actions">/)?.[1] ?? "";
      const privacy = copy.match(/<p class="hero-privacy">([\s\S]*?)<\/p>/)?.[1] ?? "";
      assert.match(privacy, /<strong>Диктовка работает без интернета после установки\.<\/strong>/);
      assert.match(privacy, /не отправляет аудио или распознанный текст в интернет/);
      assert.match(privacy, /не хранит историю диктовок/);
    }
    const toggle = (page) => page.match(/<div class="design-switch"[^>]*>[\s\S]*?<\/div>/)?.[0] ?? "";
    const darkToggle = toggle(html);
    const lightToggle = toggle(light);
    assert.match(darkToggle, /href="\.\/new\/" aria-label="Светлое оформление"/);
    assert.match(darkToggle, /aria-label="Тёмное оформление"[^>]*aria-current="page"/);
    assert.match(lightToggle, /href="\.\.\/" aria-label="Тёмное оформление"/);
    assert.match(lightToggle, /aria-label="Светлое оформление"[^>]*aria-current="page"/);
    for (const control of [darkToggle, lightToggle]) {
      assert.equal((control.match(/<svg\b/g) ?? []).length, 2);
      assert.doesNotMatch(control.replace(/<[^>]*>/g, ""), /\S/);
    }
    assert.match(html, /<main class="dark-site">/);
    assert.doesNotMatch(html, /class="light-site"/);
    assert.match(light, /<main class="light-site">/);
    assert.doesNotMatch(light, /class="dark-site"/);
    assert.match(light, /Говорите,<br\/?><span>а не печатайте\.<\/span>/);
    assert.match(light, /<summary>Другой пример<\/summary>/);
    assert.match(light, /GigaAM v4/);
    for (const id of ["how", "new", "menu", "privacy", "install", "updates"]) {
      assert.match(light, new RegExp(`id="${id}"`));
    }
    const download = /https:\/\/github\.com\/Torin2023\/PTT2me\/releases\/download\/[^"']+/g;
    assert.deepEqual(light.match(download), html.match(download));

    const files = await readdir(outputDirectory, { recursive: true });
    assert.deepEqual(
      files.filter((file) => /\.(?:[cm]?js|map)$/i.test(file)),
      [],
      "static export must not publish scripts or source maps",
    );
    await access(join(outputDirectory, ".nojekyll"));
    await assert.rejects(
      access(join(outputDirectory, "_next", "static", "chunks")),
    );
    await access(
      join(outputDirectory, "_next", "static", "_vinext_fonts"),
    );
    await access(join(outputDirectory, "favicon.svg"));
    await assert.rejects(access(join(outputDirectory, "server")));
    await assert.rejects(access(join(outputDirectory, ".vite")));
    await assert.rejects(access(join(outputDirectory, "_headers")));
    await assert.rejects(access(join(outputDirectory, ".assetsignore")));
  } finally {
    await rm(outputDirectory, { recursive: true, force: true });
  }
});

test(
  "build publishes the browser entry under the Next static asset root",
  { skip: process.env.GITHUB_PAGES_BASE_PATH !== "/PTT2me" },
  async () => {
    const assetsDirectory = new URL(
      "../dist/client/_next/static/chunks/",
      import.meta.url,
    );
    const scripts = (await readdir(assetsDirectory)).filter((file) =>
      file.endsWith(".js"),
    );
    assert.ok(scripts.length >= 4);

    const entryManifest = JSON.parse(
      await readFile(
        new URL("../dist/client/vinext-client-entry-manifest.json", import.meta.url),
        "utf8",
      ),
    );

    assert.match(
      entryManifest.appBrowserEntry,
      /^_next\/static\/chunks\/[^/]+\.js$/,
    );
  },
);
