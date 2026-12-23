# Conservative local text formatting

The formatter is called only when the user enables the "Постобработка текста" menu item, after successful recognition and before the existing insertion workflow. The preference defaults to off, persists across restarts, and is snapshotted with the queued phrase. It has no access to the microphone, filesystem, network, clipboard or model. The standard GigaAM v4 decoder, model assets, output preferences and paste timing are unchanged.

## Rules

- Explicit digit dictation (`по цифрам:` or `цифра за цифрой:`) joins only a complete sequence of single digits, retaining repetitions and leading zeros.
- Explicit `Номер:` and field labels with `номер` or `№` convert strict Russian cardinals and complete fractional identifiers; ordinary or ambiguous lists remain unchanged.
- Complete dates with an explicit `Дата:` / `Дата документа —` style label are validated against the calendar. Unmarked dates, partial dates, ranges, decimals, quotations and multiline text stay unchanged.
- No archive dictionary, inferred words, model switch or second recognition pass. No background processing, history or network communication.

Examples:

- `По цифрам: 0, 0, 5, 5, 5, 5, 2, 0.` → `По цифрам: 00555520.`
- `Номер: семь дробь два.` → `Номер: 7/2.`
- `Дата документа — 15 мая 2013 года.` → `Дата документа — 15.05.2013.`
- `Встретимся 15 мая 2013 года.`, `Номер: пять, шесть.`, `Дата: 29 февраля 2025 года.` → unchanged.

## Checks

The pure formatter is covered by positive, negative, preservation and idempotence cases. The output-preference, menu-command and queued-insertion tests verify opt-in, persistence, original text when disabled, and formatting before insertion; the controller’s existing trim and empty-result behavior is unchanged. The macOS 15 Apple Silicon CI gate remains required. Local corpus verification uses the previously recognized outputs of public RESON numeric (2993 records) and FLEURS Russian (48 records); neither corpus changed at all. This is a text-layer regression test, not a claim of improved recognition accuracy. No source dataset or transcript is added to the repository.
