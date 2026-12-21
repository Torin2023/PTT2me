import { renderWorker } from "../scripts/render-worker.mjs";
import assert from "node:assert/strict";
import { access } from "node:fs/promises";
import test from "node:test";

const root = new URL("../", import.meta.url);
const currentDownload = "https://github.com/Torin2023/PTT2me/releases/download/v3.0.1/PTT2me-3.0.1-full-macos-arm64.dmg";
const compatibleDownload = "https://github.com/Torin2023/PTT2me/releases/download/v2.0.4/PTT2me-2.0.4-full-macos-arm64.dmg";

async function renderHome() {
  const response = await renderWorker(root, "/");
  assert.equal(response.status, 200);
  return response.text();
}

test("introduces Russian and English dictation, links to the current download and states Mac requirements", async () => {
  const html = await renderHome();
  assert.match(html, /<html[^>]*lang="ru"/i);
  assert.match(html, /<title>PTT2me — локальная диктовка для macOS<\/title>/i);
  assert.match(
    html,
    /<meta name="description" content="Диктуйте сообщения и заметки по-русски или по-английски\.[^"]*GigaAM v4[^"]*">/,
  );
  assert.match(html, /<meta property="og:description" content="[^"]*GigaAM v4[^"]*">/);
  assert.match(html, /<meta name="twitter:description" content="[^"]*GigaAM v4[^"]*">/);
  assert.match(html, /Диктуйте вместо набора<span>\.<\/span>/);
  assert.match(html, /сообщений, заметок и ответов/);
  assert.match(
    html,
    /<h2>Без облака<\/h2>\s*<p>PTT2me использует нейросетевую модель распознавания речи\s*<strong>GigaAM v4<\/strong>/,
  );
  assert.match(html, /не отправляет аудио или распознанный текст в интернет/);
  assert.match(html, /не хранит историю диктовок/);
  assert.match(html, /М1 и новее|M1 и новее/);
  assert.match(html, /macOS 15\+/);
  assert.match(html, /class="preview-badge">Preview 3\.0\.1<\/span>/);
  assert.ok(html.includes(currentDownload));
  assert.match(html, /Скачать PTT2me 3\.0\.1/);
  assert.doesNotMatch(html, /\/releases\/(?:tag|download)\/v(?:1\.0\.[234]|1\.4\.0)\b/);
  for (const target of ["how", "new", "install", "updates"]) {
    assert.match(html, new RegExp(`href="#${target}"`));
    assert.match(html, new RegExp(`id="${target}"`));
  }
});

test("explains installation, macOS permission prompts and the old-version update exception", async () => {
  const html = await renderHome();
  assert.match(html, /Откройте скачанный DMG и перетащите PTT2me в «Программы»/);
  for (const text of [/микрофону/, /мониторинг ввода/, /универсальный доступ/]) {
    assert.match(html, text);
  }
  assert.match(html, /«Всё равно открыть»/);
  assert.match(html, /Разрешите запуск только PTT2me\. Отключать защиту macOS не нужно/);
  assert.match(html, /«Проверить обновления»/);
  assert.match(html, /«Скачать обновление…»/);
  assert.match(html, /«Открыть DMG и выйти…»/);
  assert.match(html, /Если macOS снова запросит разрешения, выдайте их/);
  assert.match(html, /Если у вас версия 1\.0\.5, 1\.1\.0 или 1\.1\.1/);
  assert.match(html, /скачайте полную сборку для вашей версии macOS/);
  assert.match(html, /Встроенное обновление в этих версиях не сработает/);
});

test("keeps technical details off the product page and links to the published reference", async () => {
  const html = await renderHome();
  const withoutInstall = html.replace(/<script\b[^>]*>[\s\S]*?<\/script>/gi, "").replace(/<section[^>]*id="install"[\s\S]*?<\/section>/, "");
  assert.doesNotMatch(withoutInstall, /Developer ID/);
  assert.match(html, /https:\/\/github\.com\/Torin2023\/PTT2me\/releases\/tag\/v3\.0\.1/);
  assert.match(html, /https:\/\/github\.com\/Torin2023\/PTT2me\/blob\/main\/README\.md/);
  assert.doesNotMatch(
    html,
    /SHA-256|RNN-T|contenteditable|Command-V|tccutil|PermissionsResetForBuild|~\/Library\//i,
  );
  assert.doesNotMatch(html, /releases\/download\/v3\.0\.1\/[^"']+\.sha256/);
  assert.doesNotMatch(html, /codex-preview|react-loading-skeleton|Your site is taking shape/i);
});

test("removes the disposable starter preview", async () => {
  await assert.rejects(access(new URL("app/_sites-preview", root)));
});

test("describes only the published PTT2me menu", async () => {
  const html = await renderHome();
  assert.match(html, /href="#menu"/);
  const guide = html.match(/<section[^>]*id="menu"[\s\S]*?<\/section>/)?.[0] ?? "";
  assert.match(guide, /Как пользоваться меню/);
  assert.match(guide, /пункты опубликованной версии 3\.0\.1/);
  for (const label of [
    "Статус и версия",
    "Готово, Запись…, Распознавание…",
    "PTT2me 3.0.1",
    "Сайт PTT2me",
    "Справка…",
    "Клавиша активации",
    "Текущая: …",
    "Назначить…",
    "Сбросить на Fn / Globe",
    "Порог удержания",
    "250 мс",
    "500 мс",
    "750 мс",
    "Пробел в конце фразы",
    "Восстановление буфера",
    "Распознавание",
    "Сбалансированный",
    "Быстрый (выше нагрузка)",
    "Сейчас: …",
    "После перезапуска PTT2me: …",
    "Проверить обновления",
    "Версия устарела",
    "Скачать полную версию …",
    "Открыть DMG и выйти…",
    "Повторить открытие DMG и выйти…",
    "Повторить проверку / Повторить загрузку / Повторить",
    "Открыть настройки…",
    "Повторить подготовку модели",
    "Повторить запуск распознавания",
    "Повторить сброс разрешений",
    "Выйти",
  ]) {
    assert.ok(guide.includes(label), `menu guide is missing ${label}`);
  }
  assert.doesNotMatch(guide, /Репозиторий на GitHub|Проверить снова/);
  assert.match(guide, /диктуете несколько предложений подряд.*добавит пробел/);
  assert.match(guide, /Доступно с версии 2\.0\.1\. Меняет паузу только тогда, когда PTT2me не удалось подтвердить вставку/);
  for (const label of ["250 или 500 мс", "750 мс", "1000 мс"]) {
    assert.ok(guide.includes(label), `clipboard menu guide is missing ${label}`);
  }
  assert.doesNotMatch(html, /Готовится|пока нет в опубликованной версии/i);
});

test("announces the new updater window while retaining the older macOS path in both themes", async () => {
  for (const path of ["/", "/new/"]) {
    const response = await renderWorker(root, path);
    assert.equal(response.status, 200);
    const html = await response.text();
    const releaseNotes = html.match(/<section[^>]*id="new"[\s\S]*?<\/section>/)?.[0] ?? "";
    assert.match(releaseNotes, /Версия 3\.0\.1/);
    assert.match(releaseNotes, /отдельное окно, даже когда меню уже закрыто/);
    assert.match(releaseNotes, /сколько весит файл и сколько уже скачалось/);
    assert.match(releaseNotes, /скачивание продолжится/);
    assert.match(releaseNotes, /проверит файл/);
    assert.match(releaseNotes, /можно повторить попытку/);
    assert.match(releaseNotes, /Фоновая проверка не открывает окно/);
    const guide = html.match(/<section[^>]*id="menu"[\s\S]*?<\/section>/)?.[0] ?? "";
    assert.match(guide, /Нажмите на строку с названием и версией/);
    assert.match(guide, /PTT2me 3\.0\.1/);
    assert.match(html, /нажмите на строку с версией и выберите «Проверить обновления»/);
    assert.match(guide, /Справка….*Интернет не нужен/);
    const downloadLinks = [...html.matchAll(/href="([^"]+\.dmg)"/g)].map((match) => match[1]);
    assert.deepEqual(downloadLinks, [currentDownload, compatibleDownload]);
    assert.match(html, /href="#compatibility-macos-13-14">совместимую версию 2\.0\.4/);
    const compatibility = html.match(/<aside class="compatibility-download"[^>]*>[\s\S]*?<\/aside>/)?.[0] ?? "";
    assert.match(compatibility, /У вас macOS 13 или 14\?/);
    assert.match(compatibility, /Скачайте полную сборку PTT2me 2\.0\.4 для Mac с чипом Apple\./);
    assert.ok(compatibility.includes(`href="${compatibleDownload}">Скачать полную сборку 2.0.4</a>`));
    assert.match(html, /если уже установлена 2\.0\.4, переустанавливать её не нужно/);
    assert.match(html, /Окно обновления…/);
    assert.doesNotMatch(html, /\/releases\/(?:tag|download)\/v2\.0\.[0123]\b/);
  }
});

test("puts first-launch instructions before both full downloads in both themes", async () => {
  for (const path of ["/", "/new/"]) {
    const response = await renderWorker(root, path);
    assert.equal(response.status, 200);
    const html = await response.text();
    const install = html.match(/<section[^>]*id="install"[\s\S]*?<\/section>/)?.[0] ?? "";
    assert.match(install, /macOS 15 Sequoia или новее/);
      const compatibilityStart = install.indexOf('id="compatibility-macos-13-14"');
      assert.ok(compatibilityStart >= 0 && compatibilityStart < install.indexOf("macOS заблокирует первую попытку запуска."));
      assert.ok(compatibilityStart < install.indexOf("Откройте скачанный DMG"));
    assert.ok(install.includes(currentDownload), `${path}: missing current Full download`);
    assert.ok(install.indexOf(compatibleDownload) > install.indexOf(currentDownload), `${path}: missing or misplaced compatible Full download`);
    const beforeDownload = install.slice(0, install.indexOf(currentDownload));
    for (const phrase of [
      "macOS заблокирует первую попытку запуска.",
      "Developer ID",
      "«Всё равно открыть»",
      "PTT2me сама запросит разрешения",
      "При дальнейшем использовании больше ничего настраивать не потребуется.",
    ]) {
      assert.ok(beforeDownload.includes(phrase), `${path}: missing before download: ${phrase}`);
    }
    const nav = html.match(/<nav aria-label="Разделы сайта">[\s\S]*?<\/nav>/)?.[0] ?? "";
    for (const target of ["how", "menu", "new", "install", "updates"]) {
      assert.ok(nav.includes(`href="#${target}"`), `${path}: missing navigation to ${target}`);
    }
    assert.match(nav, /href="#install">Скачать<\/a>/);
    assert.match(html, /class="button" href="#install">Скачать и установить/);
  }
});
