export default function SiteDesignSwitch({ light }: { light: boolean }) {
  return (
    <div className="design-switch" role="group" aria-label="Оформление сайта">
      <a
        className="design-option"
        href={light ? "./" : "./new/"}
        aria-label="Светлое оформление"
        title="Светлое оформление"
        aria-current={light ? "page" : undefined}
      >
        <svg aria-hidden="true" width="19" height="19" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round">
          <circle cx="12" cy="12" r="4" />
          <path d="M12 2v2m0 16v2M2 12h2m16 0h2M5 5l1.4 1.4m11.2 11.2L19 19M5 19l1.4-1.4M17.6 6.4 19 5" />
        </svg>
      </a>
      <a
        className="design-option"
        href={light ? "../" : "./"}
        aria-label="Тёмное оформление"
        title="Тёмное оформление"
        aria-current={light ? undefined : "page"}
      >
        <svg aria-hidden="true" width="19" height="19" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round">
          <path d="M20.7 14.3A8.8 8.8 0 0 1 9.7 3.4 9 9 0 1 0 20.7 14.3Z" />
        </svg>
      </a>
    </div>
  );
}
