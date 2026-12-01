export default function LightDemo() {
  return (
    <div className="light-demo">
      <div className="light-demo-heading">
        <span>От голоса к тексту</span><span aria-hidden="true">✦</span>
      </div>
      <div className="light-demo-stage" aria-hidden="true">
        <div className="light-demo-key">fn<small>удерживайте</small></div>
        <svg viewBox="0 0 176 57" fill="none" stroke="currentColor" strokeWidth="3" strokeLinecap="round">
          <path d="M3 27v2m10-6v10m10-15v20m10-25v30m10-19v18m10-30v34m10-41v48m10-37v30m10-35v38m10-48v54m10-40v27m10-32v37m10-31v25m10-21v16m10-19v23m10-15v7m10-6v5m10-3v1" />
        </svg>
      </div>
      <div className="light-demo-bubble">
        <span>Текст в поле ввода</span>
        <p>Давай созвонимся после обеда.<i aria-hidden="true" /></p>
      </div>
      <div className="light-demo-footer">
        <span>Демо без доступа к микрофону</span>
        <details>
          <summary>Другой пример</summary>
          <p lang="en">I’ll send you the notes tomorrow.</p>
        </details>
      </div>
    </div>
  );
}
