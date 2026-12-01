import LightDemo from "./light-demo";
import SiteDesignSwitch from "./site-design-switch";
import MenuGuide from "./menu-guide";

const DOWNLOAD_URL =
  "https://github.com/Torin2023/PTT2me/releases/download/v2.0.1/PTT2me-2.0.1-full-macos-arm64.dmg";
const REPOSITORY_URL = "https://github.com/Torin2023/PTT2me";
const RELEASE_URL = `${REPOSITORY_URL}/releases/tag/v2.0.1`;
const GUIDE_URL = `${REPOSITORY_URL}/blob/main/README.md`;

const steps = [
  ["01", "Удерживайте", "Поставьте курсор в поле ввода и удерживайте Fn или выбранную клавишу."],
  ["02", "Говорите", "Диктуйте по-русски или по-английски в обычном темпе."],
  ["03", "Отпустите", "Дождитесь текста в нужном поле, не переключая окно."],
];

const waveform = [
  18, 28, 42, 30, 58, 76, 48, 86, 64, 92, 54, 72, 44, 66, 38, 52, 28, 18,
];

export default function FrontPage({ light = false }: { light?: boolean }) {
  return (
    <main className={light ? "light-site" : "dark-site"}>
      <header className="site-header" aria-label="Основная навигация">
        <a
          className="brand"
          href="#top"
          aria-label="PTT2me, к началу страницы"
        >
          {light ? (
            <span className="light-brand-mark" aria-hidden="true">
              <svg viewBox="0 0 32 32" fill="none" stroke="currentColor" strokeWidth="2.4" strokeLinecap="round" strokeLinejoin="round">
                <path d="M5 16h3l2-6 3 13 3-17 3 18 3-13 2 5h3" />
              </svg>
            </span>
          ) : <span className="brand-mark" aria-hidden="true" />}
          PTT2me
        </a>
        <div className="header-actions">
          <nav aria-label="Разделы сайта">
            <a href="#how">Как работает</a>
            <a href="#menu">Меню</a>
            <a href="#new">Что нового</a>
            <a href="#install">Установка</a>
            <a href="#updates">Обновление</a>
            <a className="button button-small" href={DOWNLOAD_URL}>
              Скачать
            </a>
          </nav>
          <SiteDesignSwitch light={light} />
        </div>
      </header>

      <section className="hero" id="top">
        {!light && <div className="hero-glow" aria-hidden="true" />}
        <div className="hero-copy">
          <p className="eyebrow">
            <span className="eyebrow-line" aria-hidden="true" />
            Локальная диктовка для macOS
            <span className="preview-badge">Preview 2.0.1</span>
          </p>
          <h1>
            {light ? <>Говорите,<br /><span>а не печатайте.</span></> : <>Диктуйте вместо набора<span>.</span></>}
          </h1>
          <p className="lede">
            {light ? (
              <>Зажмите Fn, скажите фразу и отпустите. PTT2me вставит текст там,
              где стоит курсор: в чате, заметках или письме.</>
            ) : (
              <>Зажмите клавишу, скажите фразу по-русски или по-английски и отпустите.
              PTT2me превратит её в текст и вставит там, где стоит курсор.
              Для сообщений, заметок и ответов, которые проще сказать, чем набрать.</>
            )}
          </p>
          <p className="hero-privacy">
            <strong>Диктовка работает без интернета после установки.</strong>
            <span>
              PTT2me не отправляет аудио или распознанный текст в интернет
              и не хранит историю диктовок.
            </span>
          </p>
          <div className="hero-actions">
            <a className="button" href={DOWNLOAD_URL}>
              Скачать PTT2me 2.0.1
              <span aria-hidden="true">↘</span>
            </a>
            <a className="text-link" href="#install">
              Как установить
              <span aria-hidden="true">↓</span>
            </a>
          </div>
          <p className="compatibility">
            Для Mac с чипом Apple (M1 и новее) и macOS 13+
          </p>
        </div>

        {light ? <LightDemo /> : (
          <div
            className="dictation-demo"
            aria-label="Схема: удерживайте выбранную клавишу, говорите и получите текст"
          >
            <div className="demo-topline">
              <span>PTT2me</span>
              <span className="live-state">
                <i aria-hidden="true" />
                Слушаю
              </span>
            </div>
            <div className="demo-stage">
              <div className="fn-key" aria-hidden="true">
                <span>fn</span>
                <small>держите</small>
              </div>
              <div className="waveform" aria-hidden="true">
                {waveform.map((height, index) => (
                  <i
                    key={`${height}-${index}`}
                    style={{ "--bar-height": `${height}%` } as React.CSSProperties}
                  />
                ))}
              </div>
            </div>
            <div className="transcript">
              <span aria-hidden="true">Aa</span>
              <p>
                Встречаемся завтра
                <br />в десять.
              </p>
              <i aria-hidden="true" />
            </div>
            <div className="demo-caption">
              <span>Клавиша удерживается</span>
              <span>Локально на Mac</span>
            </div>
          </div>
        )}
      </section>

      <section className="highlights" aria-label="Преимущества">
        <article>
          <span>01</span>
          <h2>Без облака</h2>
          <p>
            PTT2me использует нейросетевую модель распознавания речи <strong>GigaAM v4</strong>.
            После установки можно диктовать даже без интернета.
          </p>
        </article>
        <article>
          <span>02</span>
          <h2>Ваша клавиша</h2>
          <p>
            Используйте Fn или назначьте удобную клавишу в меню PTT2me.
          </p>
        </article>
        <article>
          <span>03</span>
          <h2>Сразу в поле ввода</h2>
          <p>Текст появляется у курсора, без копирования из отдельного окна.</p>
        </article>
      </section>

      <section className="section how-section" id="how">
        <div className="section-heading">
          <p className="eyebrow">Один привычный жест</p>
          <h2>{light ? "Три простых шага" : "Нажали. Сказали. Продолжили."}</h2>
        </div>
        <div className="steps">
          {steps.map(([number, title, body]) => (
            <article key={number}>
              <span>{number}</span>
              <div className="step-icon" aria-hidden="true">
                {number === "01" ? "fn" : number === "02" ? "≈" : "Aa"}
              </div>
              <h3>{title}</h3>
              <p>{body}</p>
            </article>
          ))}
        </div>
        <p className="fine-print">
          Диктуйте короткими фразами: одна запись длится до 25 секунд.{" "}
          <a href="#menu">Посмотреть настройки меню</a>.
        </p>
      </section>

      <section className="section updates-section" id="new" aria-labelledby="new-title">
        <div className="section-heading">
          <p className="eyebrow">Версия 2.0.1</p>
          <h2 id="new-title">Что нового</h2>
        </div>
        <div className="update-cards">
          <article>
            <h3>Буфер быстрее возвращается к прежнему содержимому</h3>
            <p>
              Как только PTT2me подтверждает, что текст вставлен в то же поле,
              приложение возвращает содержимое буфера обмена. Если вы уже
              скопировали что-то новое, оно останется в буфере.
            </p>
          </article>
          <article>
            <h3>Пауза, если вставку не удалось подтвердить</h3>
            <p>
              Если подтвердить вставку не удалось, PTT2me ждёт 750 мс по умолчанию.
              Можно выбрать 250, 500, 750 или 1000 мс.
              Выбор сохраняется после перезапуска.
            </p>
          </article>
        </div>
        <p className="fine-print">
          <a href="#menu">Как настроить восстановление буфера</a>
        </p>
      </section>

      <MenuGuide />

      <section className="section privacy" id="privacy">
        <div className="privacy-orbit" aria-hidden="true">
          <span className="orbit-one" />
          <span className="orbit-two" />
          <span className="privacy-core">⌁</span>
        </div>
        <div className="privacy-copy">
          <p className="eyebrow">Ваши слова остаются вашими</p>
          <h2>Диктовка остаётся на Mac.</h2>
          <p>
            PTT2me не отправляет аудио или распознанный текст в интернет
            и не хранит историю диктовок.
          </p>
          <div className="privacy-facts" aria-label="Факты о приватности">
            <span>Нет аккаунта</span>
            <span>Нет аналитики</span>
            <span>Нет истории</span>
          </div>
        </div>
      </section>

      <section className="section install" id="install">
        <div className="install-copy">
          <p className="eyebrow">Первый запуск</p>
          <h2>Установите PTT2me</h2>
          <p>Для Mac с чипом Apple (M1 и новее) и macOS 13 Ventura или новее.</p>
          <a className="button" href={DOWNLOAD_URL}>
            Скачать PTT2me 2.0.1
            <span aria-hidden="true">↘</span>
          </a>
        </div>
        <ol>
          <li>
            <span>1</span>
            <p>Откройте скачанный DMG и перетащите PTT2me в «Программы».</p>
          </li>
          <li>
            <span>2</span>
            <p>Запустите PTT2me из «Программ». Значок появится в строке меню.</p>
          </li>
          <li>
            <span>3</span>
            <p>
              Разрешите доступ к микрофону для записи, мониторинг ввода для
              клавиши диктовки и универсальный доступ для вставки текста.
              PTT2me подскажет, какие настройки открыть.
            </p>
          </li>
        </ol>
      </section>

      <section className="section updates-section" aria-labelledby="support">
        <div className="section-heading">
          <p className="eyebrow">Помощь</p>
          <h2 id="support">Если что-то пошло не так</h2>
        </div>
        <div className="update-cards">
          <article>
            <h3>macOS не открывает PTT2me</h3>
            <p>
              Это предварительная версия. Если вы скачали её по ссылке выше,
              после попытки запуска откройте «Настройки системы» →
              «Конфиденциальность и безопасность» → «Открыть всё равно».
              Разрешите запуск только PTT2me. Отключать защиту macOS не нужно.
            </p>
          </article>
          <article>
            <h3>Текст не появился</h3>
            <p>
              Убедитесь, что курсор стоит в обычном поле ввода и окно осталось
              открытым. В поля паролей PTT2me текст не вставляет.
              Если разрешений не хватает, в меню приложения есть
              «Открыть настройки…».
            </p>
          </article>
        </div>
      </section>

      <section className="section updates-section" id="updates">
        <div className="section-heading">
          <p className="eyebrow">Уже пользуетесь PTT2me?</p>
          <h2>Обновите приложение</h2>
        </div>
        <div className="update-flow">
          <p>Если переходите с версии 1.x, выберите полную сборку: в ней уже есть всё для диктовки.</p>
          <ol>
            <li>В меню PTT2me выберите «Проверить обновления…».</li>
            <li>Если доступна новая версия, выберите «Скачать обновление…».</li>
            <li>
              Выберите «Открыть DMG и выйти…» и замените PTT2me в папке
              «Программы». После запуска выдайте разрешения заново.
            </li>
          </ol>
          <p className="update-legacy">
            Если у вас версия 1.0.5, 1.1.0 или 1.1.1,{" "}
            <a href={DOWNLOAD_URL}>скачайте 2.0.1 по прямой ссылке</a> и замените приложение
            в «Программах». Встроенное обновление в этих версиях не сработает.
          </p>
        </div>
      </section>

      <footer>
        <a className="brand" href="#top">
          <span className="brand-mark" aria-hidden="true" />
          PTT2me
        </a>
        <div>
          <a href={RELEASE_URL}>О версии 2.0.1</a>
          <a href={GUIDE_URL}>Документация</a>
          <a href={REPOSITORY_URL}>Исходный код</a>
        </div>
      </footer>
    </main>
  );
}
