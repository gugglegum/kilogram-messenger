# Desktop Kilogram: один аккаунт и несколько переписок

2026-12-02. **Проект для архитектурного review, реализации GUI здесь нет.** База — опубликованный и проверенный `0cd872536a56c28ddb4766d062fdaa310631e723` (parent `cdda882ace6acad836055dc33cf82610f149bc4a`). Предыдущий multi-contact LOCAL_PASS не является GUI/LAN/NAT приёмкой. Этот документ выполняет [desktop outcome](E:/AI-Projects/kilogram-p2p-messenger/ai-docs/tasks/usable-peer-chat-desktop-outcome.md). Изменяются только документ и отдельные evidence-файлы; product/schema/dependencies/EXE не меняются, сборок, тестов, запусков, SSH/B probes и изменений Windows нет.

## Рекомендуемое решение

Оставить **eframe/egui 0.33.3 + Glow**, существующий `kilogram-windows.exe` и принятый AccountHost. Выделить внутри **существующей библиотеки `kilogram-cli`** публичный узкий модуль `peer_app`, который обслуживает графический и терминальный presenter. Сам `peer_chat` с Host/Local/control/following остаётся единственной внутренней реализацией: переносится из private binary module в private library module, а не копируется для GUI. GUI вызывает типизированный API, не пишет slash-команды в stdin и не обращается к произвольным административным IPC/CLI операциям.

Причина выбора именно этой границы сейчас: `account::convert/run` уже использует library `ordered_dialog::runtime2::account::{legacy_preflight,migrate}`. Preflight включает настоящую проверку через Owner2, а не только чтение JSON. Вынести Host в новый независимый app crate без этого учёта означало бы цикл `cli -> app -> cli`, дублирование runtime/preflight либо ещё одно крупное перемещение runtime. First-dialog в production не зависит от `kilogram-state` (она только dev-dependency); незаметно перенести туда DB/Owner2 работу тоже нельзя. Модуль в текущей CLI library сохраняет эти реальные зависимости и позволяет провести GUI outcome одной реализацией. Цена — GUI линкуется с более широкой CLI library; её административные модули не становятся UI API и не запускаются. Выделение общего crate в будущем возможно, но не prerequisite GUI.

Содержательный альтернативный вариант — typed pipe к отдельному `kilogram-peer.exe`, а не raw stdin. Он сохранил бы прежний control-listener EXE, но потребовал бы нового session transport, сериализованных ticket capabilities, аутентификации клиента, третьего процесса и дополнительного parent/child recovery. Для первого GUI выбираю in-process facade/worker: прежние opaque Arc/origin bindings можно сохранить без нового IPC протокола. GUI не содержит второй account engine. Сетевой data/runtime процесс остаётся прежним `kilogram-cli.exe`.

```mermaid
flowchart LR
  G[eframe: AccountDesktopApp] -->|типизированный ingress| A[kilogram_cli::peer_app]
  T[kilogram-peer: terminal presenter] -->|тот же ingress| A
  A --> H[один AccountHost на worker]
  H --> C[control / discovery: public setup artifacts]
  H --> S[AccountSession: один retained child]
  S --> R[kilogram-cli ordered account-run]
  R --> O[Owner2 / RuntimeRepository / StateDirectoryLock]
  O --> D[одна зашифрованная DB]
  H --> F[серийные существующие Root-only helpers]
  A -->|bounded views / receipts / отдельный secret handoff| G
  A -->|terminal events + JSONL compatibility| T
```

В штатной account-сессии GUI thread не владеет DB, DeviceMaterial, Setup, Client3 или runtime process handle. Они находятся в общем coordinator/owned-session worker. Четыре контакта/восемь wire contexts, control total2/outgoing1, прежние data/link/mailbox/credit quotas и одна очередь Root-only signing сохраняются. Миграция — уже принятый **последовательный** lease handoff: stopped legacy owner → проверка/единственный conversion commit → release краткого DB lease → новый child Owner2. Второго одновременного writer нет.

## Что подтверждено исходниками

Ссылки ниже относятся к указанной базе; это факты о коде, не о запущенном GUI. Machine-readable anchors/source pins сохраняются отдельно в design evidence.

| Source anchor | Факт и следствие для реализации |
| --- | --- |
| [Cargo.toml:54](E:/AI-Projects/kilogram-p2p-messenger/Cargo.toml:54), [Windows Cargo.toml:13](E:/AI-Projects/kilogram-p2p-messenger/apps/kilogram-windows/Cargo.toml:13) | eframe уже pinned, Glow/default fonts/AccessKit включены. Новый web UI engine не нужен. |
| [Windows lib.rs:81](E:/AI-Projects/kilogram-p2p-messenger/apps/kilogram-windows/src/lib.rs:81) | Есть обычное native окно, NativeOptions и eframe entry. Это пригодный shell. |
| [Windows lib.rs:3351](E:/AI-Projects/kilogram-p2p-messenger/apps/kilogram-windows/src/lib.rs:3351), [lib.rs:3383](E:/AI-Projects/kilogram-p2p-messenger/apps/kilogram-windows/src/lib.rs:3383) | KilogramApp одновременно конструирует legacy model/worker/watcher и fresh pilot. Новый account mode должен выбираться ДО этих конструкторов, а не добавляться ещё одним флагом внутри старого view. |
| [lib.rs:1457](E:/AI-Projects/kilogram-p2p-messenger/apps/kilogram-windows/src/lib.rs:1457), [lib.rs:2070](E:/AI-Projects/kilogram-p2p-messenger/apps/kilogram-windows/src/lib.rs:2070) | RuntimeWorker обслуживает legacy requests; каналы unbounded, worker выполняет block_on. Это не готовый новый AccountHost adapter. |
| [fresh_onboarding/mod.rs:114](E:/AI-Projects/kilogram-p2p-messenger/apps/kilogram-windows/src/fresh_onboarding/mod.rs:114), [mod.rs:337](E:/AI-Projects/kilogram-p2p-messenger/apps/kilogram-windows/src/fresh_onboarding/mod.rs:337) | Pilot держит single-peer Setup, файлы preview/consent/locators; отдельный ручной LAN/IP choice. Этот onboarding не переносится в основной сценарий. |
| [mod.rs:668](E:/AI-Projects/kilogram-p2p-messenger/apps/kilogram-windows/src/fresh_onboarding/mod.rs:668), [mod.rs:748](E:/AI-Projects/kilogram-p2p-messenger/apps/kilogram-windows/src/fresh_onboarding/mod.rs:748) | Есть CancelClose и polling owned work; review/period ещё вызываются из draw. Длительные проверки/crypto не должны остаться в новом render path. |
| [dialog.rs:23](E:/AI-Projects/kilogram-p2p-messenger/apps/kilogram-windows/src/fresh_onboarding/dialog.rs:23), [dialog.rs:277](E:/AI-Projects/kilogram-p2p-messenger/apps/kilogram-windows/src/fresh_onboarding/dialog.rs:277), [dialog.rs:301](E:/AI-Projects/kilogram-p2p-messenger/apps/kilogram-windows/src/fresh_onboarding/dialog.rs:301) | Уже есть bounded text buffer и draft revision/receipt association. Можно переиспользовать presentation primitives, расширив ключ со slot до полного conversation binding. Сам Work/old runtime interface не переиспользуется как account API. |
| [lib.rs:9764](E:/AI-Projects/kilogram-p2p-messenger/apps/kilogram-windows/src/lib.rs:9764) | Старый Drop синхронно shutdown/wait/kill на UI lifecycle. Новый интерфейс должен дождаться worker proof асинхронно, а не блокировать repaint этим Drop. |
| [CLI lib.rs:1](E:/AI-Projects/kilogram-p2p-messenger/apps/kilogram-cli/src/lib.rs:1), [peer binary:6](E:/AI-Projects/kilogram-p2p-messenger/apps/kilogram-cli/src/bin/kilogram-peer.rs:6) | Library target уже существует; peer_chat сейчас подключён только к binary через path. Можно открыть facade без нового engine/crate. |
| [peer binary:39](E:/AI-Projects/kilogram-p2p-messenger/apps/kilogram-cli/src/bin/kilogram-peer.rs:39), [peer_chat.rs:50](E:/AI-Projects/kilogram-p2p-messenger/apps/kilogram-cli/src/peer_chat.rs:50), [continuity.rs:58](E:/AI-Projects/kilogram-p2p-messenger/apps/kilogram-cli/src/peer_chat/continuity.rs:58) | Peer EXE проксирует скрытые helper commands; current_exe используется как helper. При запуске из GUI это станет GUI EXE! Обязателен явный ToolPaths с CLI/bootstrap siblings; запускать GUI с ordered/helper args нельзя. |
| [peer_chat.rs:62](E:/AI-Projects/kilogram-p2p-messenger/apps/kilogram-cli/src/peer_chat.rs:62), [decision.rs:206](E:/AI-Projects/kilogram-p2p-messenger/apps/kilogram-cli/src/peer_chat/decision.rs:206) | Ui совмещает stdin/stdout с control/decisions. Именно этот шов разделяется на engine, typed ingress и presenters. |
| [decision.rs:1](E:/AI-Projects/kilogram-p2p-messenger/apps/kilogram-cli/src/peer_chat/decision.rs:1), [selection.rs:8](E:/AI-Projects/kilogram-p2p-messenger/apps/kilogram-cli/src/peer_chat/selection.rs:8), [selection.rs:92](E:/AI-Projects/kilogram-p2p-messenger/apps/kilogram-cli/src/peer_chat/selection.rs:92) | Tickets/origin/generations и full account/incarnation/relationship/context/peer bindings уже есть. Clear-before-enqueue, а не lookup selection при dequeue, обязателен и для GUI. |
| [account.rs:68](E:/AI-Projects/kilogram-p2p-messenger/apps/kilogram-cli/src/peer_chat/account.rs:68), [account.rs:104](E:/AI-Projects/kilogram-p2p-messenger/apps/kilogram-cli/src/peer_chat/account.rs:104), [display.rs:390](E:/AI-Projects/kilogram-p2p-messenger/apps/kilogram-cli/src/peer_chat/account/display.rs:390) | Один Host и canonical approved; точный initial subject восстанавливается после partial add. Не выдавать peer Some за согласие. |
| [control_budget.rs:15](E:/AI-Projects/kilogram-p2p-messenger/apps/kilogram-cli/src/peer_chat/account/control_budget.rs:15), [account.rs:268](E:/AI-Projects/kilogram-p2p-messenger/apps/kilogram-cli/src/peer_chat/account.rs:268) | Принятые total2/outgoing1 и conversion с retained Setup lock. GUI не добавляет отдельные per-contact owners/quotas. |
| [runtime account.rs:17](E:/AI-Projects/kilogram-p2p-messenger/apps/kilogram-cli/src/ordered_dialog/runtime2/account.rs:17), [account.rs:160](E:/AI-Projects/kilogram-p2p-messenger/apps/kilogram-cli/src/ordered_dialog/runtime2/account.rs:160) | Real legacy preflight, Owner2 restoration и account IPC до сетевого bind. Не подменять preflight облегчённой GUI-проверкой. |
| [commands.rs:422](E:/AI-Projects/kilogram-p2p-messenger/apps/kilogram-cli/src/ordered_dialog/runtime2/account/commands.rs:422), [bridge.rs:62](E:/AI-Projects/kilogram-p2p-messenger/crates/kilogram-first-dialog/src/account/bridge.rs:62) | Approval CAS/full predecessor и actual successor readback остаются последним durable gate под текущим subject. |
| [AccountSession:15](E:/AI-Projects/kilogram-p2p-messenger/crates/kilogram-first-dialog/src/connection/account.rs:15), [AccountSession:141](E:/AI-Projects/kilogram-p2p-messenger/crates/kilogram-first-dialog/src/connection/account.rs:141) | Retained child/descriptor, ordinary shutdown, reaped/EOF/forced distinction уже реализованы. Работать с ними на blocking lane, не в renderer. |
| [AccountMessenger:116](E:/AI-Projects/kilogram-p2p-messenger/crates/kilogram-first-dialog/src/account/messaging.rs:116), [send_recovery.rs:21](E:/AI-Projects/kilogram-p2p-messenger/crates/kilogram-first-dialog/src/send_recovery.rs:21) | Scoped protected intent/reconciliation готов. Profile2 внутри messenger — непубликуемая projection для intent AAD, не второй запускаемый runtime. |
| [following.rs:12](E:/AI-Projects/kilogram-p2p-messenger/apps/kilogram-cli/src/peer_chat/account/following.rs:12) | Background receive независим от selection; checkpoint двигается после успешного stdout emit. Для GUI enqueue event не заменяет applied receipt — см. ниже. |
| [presentation.rs:167](E:/AI-Projects/kilogram-p2p-messenger/apps/kilogram-cli/src/peer_chat/presentation.rs:167), [messaging DTO:50](E:/AI-Projects/kilogram-p2p-messenger/crates/kilogram-runtime-ipc/src/ordered2/messaging.rs:50) | Текущая свежесть route2s и Queued/Materialized/Delivered — разные факты. GUI не придумывает presence/read receipts. |

## Граница модулей и процессов

В следующем implementation outcome:

| Место | Конкретная ответственность |
| --- | --- |
| `apps/kilogram-cli/src/lib.rs`, новый `peer_app.rs`/`peer_app/{api,views,ingress,presentation}.rs` | Private `mod peer_chat` + публичная sealed facade. Типы view/actions/receipts, bounded ports, shared lightweight ingress gates. Нет зависимости от egui. |
| Existing `peer_chat.rs`, `peer_chat/{decision,selection,account,account/display,account/following,continuity,presentation}.rs` | Извлечь семантические handlers из строкового dispatch; startup/human waits становятся suspendable states. Host/control/PairStore/renewal/send recovery остаются одними. Чтение истории не ждёт человеческого решения/Root signer. |
| `apps/kilogram-cli/src/bin/kilogram-peer.rs` + terminal presenter | Только args, Ctrl-C/stdin lifecycle, terminal parsing и прежняя JSONL проекция. Literal GUI text никогда не проходит этот parser. `run_terminal` использует тот же core. |
| `apps/kilogram-windows/src/{lib,main}.rs`, новый `account_desktop/{model,ingress,render,profile,close}.rs` | Выбор режима до конструкторов; eframe layout, bounded drafts/history cache, UI frame/gesture gates, event drain/repaint. Ни filesystem crypto, ни IPC wait, ни helper execution из `update`. |
| Windows Cargo.toml/Cargo.lock | Добавить path dependency на существующую `kilogram-cli` library. Нового GUI stack или второго account crate не требуется. Изменение лишь запланировано. |
| Existing first-dialog/runtime2 | Существующие account API, storage/schema/wire/permission policy не переписываются. Допустимы необходимые typed adapters вокруг текущих closed operations; не generic execute-admin и не новая Root authority. |
| Existing build/kit scripts | Будущая сборка четвёртого EXE, manifest всех siblings, стабильные пути, idle/source/image gates. Ни один старый archived helper не правится на месте. |

Внутри library ссылки `kilogram_cli::...` заменяются на `crate::...`; private visibility paths сохраняют узкий scope. Не создавать параллельную старую binary-копию core. `ToolPaths {runtime_cli, bootstrap}` задаётся один раз из проверенного bundle layout: все current_exe helper/history/continuity callsites получают CLI path явно. У GUI нет режима hidden helper forwarding.

Один std worker владеет Tokio runtime/core; GUI передаёт intent неблокирующим методом и читает snapshots. Accepted blocking work сохраняет ownership/join, Root signer остаётся serial. Пока человек читает слова/решение, core не держит Local/signer mutex и не занимает network permit. Существующая общая очередь строк не должна превращаться в очередь, заблокированную `Ui.confirm`: state machine продолжает обслуживать history/other contacts/close. Read-only IPC queries bounded отдельно (queue8, не более2 исполняемых и1 запроса на context); они не берут mutable Local/Root signer. Для binding используется verified catalogue, а не чтение mutable Setup под долгим signer lock.

## Типизированный API и точка захвата ввода

Ниже контракт, а не уже существующие Rust declarations. Все handles ниже с private fields; UI не конструирует account/context IDs, cursor MAC, proposal ID или expected_hash вручную. Scope включает unique window/core epoch, canonical profile identity; после открытия — account, persistent incarnation и owned-runtime instance. Conversation binding содержит relationship, context и peer account/device/certificate, как нынешний Binding. Label не ключ. Validated label сохраняет прежние ограничения длины/управляющих символов/`/`; GUI не использует пробелы как разбор команды. Message text не trim-ится: `valid_text` требует лишь непустые bytes и текущий cap4096, whitespace-only не получает новую policy.

```rust
// Только private captured intents попадают в bounded command queue.
struct AppHandle { /* ingress gate + stop + read-only view port */ }
struct ChoiceRef { /* catalogue origin/revision + immutable Binding */ }
struct PreparedSelection { /* origin + nonwrapping change generation */ }
struct PresentedTarget { /* Binding + selection generation + window epoch */ }
struct DecisionOffer { /* opaque current subject reference; not approval */ }
struct PresentedDecision { /* exact subject + display generation + origin */ }
struct DraftRef { /* conversation or unbound + checked revision */ }
struct PageRef { /* conversation + page generation + opaque cursor */ }
struct SendRef { /* original business request, target, draft revision */ }

// Representative facade operations; no Execute(String), shell args or raw Value API.
start_account_creation();                 // explicit welcome action, existing profile never bootstrapped
inspect_invitation(bounded_link);
create_invitation(local_label);
begin_selection(displayed_choice_ref);    // revoke visible target/prompts BEFORE try_send
present_selection(prepared, frame_receipt);
capture_send(presented_target, draft_ref, bounded_utf8);
present_decision(offer_ref, frame_receipt);
decide(presented_decision, AcceptOrDecline);
load_history(conversation_ref, page_ref);
inspect_original_send(send_ref);
retry_original_send(send_ref);            // SAME request/text only when recovery permits it
prepare_renewal(conversation_ref);
cancel_unresolved(presented_cancel_ref);
begin_close();                           // out-of-band stop/revoke, not queued behind work
```

Return of `capture_send/decide/...` is **Enqueued(action_ref)** or **NotEnqueued(reason)**, not durable success. Core returns the original action/send reference in later receipts. GUI receives a typed `AccountView`, `SelectionPrepared`, `DecisionOffered/Replaced/Applied`, `HistoryBatch`, `SendChanged`, `CloseReport`, and sanitized `Problem`. Recovery words use a separate single-consumer secret delivery, never `AccountView`, Debug, JSONL diagnostics or a cloneable event snapshot.

Минимальные DTO/receipts (также будущий контракт, не существующие объявления):

```rust
struct AccountView {
    scope: ScopeRef, revision: ViewRevision, local: LocalAvailability,
    contacts: Bounded<ContactView, 4>, decisions: Bounded<DecisionOffer, 8>,
    actions: Bounded<ActionSummary, 16>, lifecycle: Lifecycle,
}
struct ContactView {
    choice: ChoiceRef, label: DisplayLabel, initial: InitialApprovalState,
    conversations: Bounded<ConversationView, 2>,
}
struct ConversationView {
    reference: ConversationRef, permission: PermissionView,
    connection: ConnectionView, route: Option<RouteObservation>,
    local_history: HistoryAvailability, pending_delivery: PendingSummary,
}
struct RouteObservation { /* actual context + instance + sampled_at + selected path */ }
struct HistoryBatch { /* context, page generation, rows<=32, from/to cursor, ApplyRef */ }
struct ActionReceipt { /* original ActionRef + KnownSuccess / KnownRefusal / Unconfirmed */ }
struct CloseReport { /* primary?, cleanup?, forced/reaped/EOF/job/lease facts */ }
// acknowledge_receipt(ActionRef) releases only an already applied receipt slot.
// acknowledge_history(ApplyRef) advances only that verified observer batch.
```

`ConnectionView` не содержит новое доказательство authority: это offline/checking/connecting/live с исходным временем наблюдения. `PermissionView` содержит current/pending/expired/refused и verified terms/показанные даты; ни label, ни route не заменяют его. `HistoryAvailability` — loading/verified/page-problem/storage-blocked; `LocalAvailability` не превращает любую ошибку в offline. Action summaries позволяют прочитать точный terminal receipt повторно, если уведомление coalesced. В DTO нет Secret, Setup, Client3, generic JSON или произвольного пути исполнения.

Mutation queue capacity16 preserves the existing ingress bound. One pending add flow, at most one mutating flow per relationship, at most one Root helper; bounded read lane above. A watch/latest snapshot (capacity1) coalesces status, not durable outcomes. Action table capacity16 includes pending and completed-but-unacknowledged receipts; a slot is reserved before Enqueued and released only after GUI application/acknowledgement or conclusively closed session. Queue/table exhaustion is explicit NotEnqueued, with draft retained. Close, decision/selection revocation and stop are independent atomics/notify and cannot wait for queue capacity. No unbounded channel or per-frame spawn. Generation overflow fails closed; no wrapping ABA counters.

**Display is not event enqueue.** Core offers a non-actionable immutable candidate. Terminal presenter may mark it shown after successful stdout flush; GUI does so only after producing a complete logical frame with that exact subject and a matching view epoch. Core memory gate then issues the opaque presented target/decision. GUI never calls `Ingress::line("/accept")` to have it stamp whatever prompt is current.

New decision/target controls are input-inactive on their first frame; activation does not retrospectively assign that frame's input a new binding. At frame ingress retain the prior presented generation before applying worker updates. Widget IDs include window/scope/context/decision generation; mouse down/up must belong to the same decision widget. No default Enter approval: keyboard confirmation requires explicit focus in the current card and a fresh non-repeat gesture after presentation. Replacement clears focus/checkbox/gesture state. IME composition retains its originating editor binding; a late commit never becomes a new contact's message. Ambiguous same-frame selection plus send is left unsent, not guessed by widget rendering order.

`begin_selection` clears both visible target and decision visibility immediately, even for full queue, failed lookup or two rapid choices. While selection is pending, subsequent text goes to one bounded **unbound draft**, never automatically to old B or future C. After the new conversation is actually active, a separate «Вставить этот черновик сюда» action may copy it into that conversation's draft; sending is another action. Previously captured B send stays B and may finish if B's binding/permission still validates; its late receipt cannot clear C's draft. Old decision actions are revoked by navigation, even after B→C→B.

Before persistence/sign/install core takes the same Local/Setup mutex used for receive/replacement, derives the **actual current** subject, verifies exact ticket/origin/window/generation/current time and applies the existing approval/renewal path. Keep the full predecessor CAS/readback and cleanup gates. A changed offer is never accepted by re-looking up the currently displayed card at dequeue. Consume/revoke under the short prompt gate, mark it Applying, then release that gate before long work while retaining the required Local/signer ownership; an Applying offer cannot be re-presented by a stale snapshot. GUI calls use nonblocking/try-lock memory gates, never a mutex held across IPC/signing.

| Interleaving | Required outcome |
| --- | --- |
| Captured B send, then select C | Original B target/request/draft revision; no C row or draft clearing. |
| Select C, queue full, then type/send | Target remains unbound; text retained unsent. No fallback to B and no stamping C on dequeue. |
| Select C then B; late C ready/history | Latest change generation wins; no C frame/action authority in B. |
| Seen X, clicked X; Y arrives before dispatch | X refuses under Local lock before writes/signatures; Y needs fresh displayed action. |
| Pointer down X, replacement Y, pointer up | Unique widget/gesture identity prevents Y action; old X also refuses. |
| Help/status/close a drawer | No approval or implicit decline. Esc hides/revokes the view, keeps unresolved domain state. |
| Edit invitation after preview X | Revoke X preview/ticket immediately; invalid Y cannot leave an actionable X card. Durable partial add instead resumes its saved exact subject. |
| Close/reopen/profile epoch change, late result | Old UI references have no authority. Durable approved/pending state is reread without replaying an old UI ticket. |

## Экран и пользовательские состояния

Обычный комплект: `<kit>/app/kilogram-windows.exe` со стабильными CLI/bootstrap siblings; profile — `<kit>/profile`. Direct double-click и optional `Start.cmd` выбирают один и тот же путь **от расположения bundle, не CWD**. Вне этого layout требуется явный profile option/понятная ошибка, а не создание другого аккаунта в неожиданной папке. Явный `--profile` для тестов/ярлыка планируется добавить; терминал для обычного пользователя не нужен. Не искать и не переносить личные профили автоматически. Profile picker, installer, file/URI association, tray/autostart и OS notifications не входят в первый GUI outcome.

Макет для 1000×720; минимальный размер остаётся пригодным на обычном ноутбуке, при узком окне список контактов становится отдельной панелью:

```text
┌ Kilogram ───────────────────────────────────────────────────────────┐
│ Собеседники       [+ Добавить] │ Анна                 Напрямую  [⋯] │
│                               │ История доступна на этом устройстве│
│ Анна                   ●  2   │                                   │
│ Борис         Ожидает решения  │       сообщения / время / доставка │
│ Вера                    1     │                                   │
│                               │ [Показать предыдущие сообщения]    │
│ [Требуется решение: 1]         ├───────────────────────────────────┤
│                               │ черновик именно Анны              │
│ [О приложении / состоянии]    │ Shift+Enter — строка    [Отправить]│
└───────────────────────────────────────────────────────────────────┘
```

Contact search здесь — фильтр максимум4 локальных имён, не network directory. При исчерпанной capacity Add объясняет текущий лимит, не предлагает reset/новый аккаунт и не создаёт пятую pending relationship. Primary chat — одна переписка на человека. Вторая wire context не становится другим человеком или группой: если в ней есть прежние/новые входящие данные, показать раскрываемую «Дополнительная история» с отдельным badge и draft. Обе contexts продолжают приниматься в фоне, даже когда вторая ещё скрыта как пустая. Хранить их раздельно, не объединять события/курсор/authority. Общий device credential/control endpoint сохраняет нынешнюю возможность корреляции технических метаданных между контактами; E2EE и отдельные contexts не доказывают unlinkability. Новый crypto/pseudonym protocol для сокрытия этого факта в GUI outcome не вводится.

**Первое открытие.** Welcome «Ваши сообщения хранятся на ваших устройствах» → явное «Создать аккаунт». Можно заранее вставить одну invitation link в отдельное поле; bounded decode ещё не доказывает собеседника и не подтверждает общение. Bootstrap создаёт один account/device без fake contacts. Dedicated recovery screen: «Сохраните слова восстановления», private reveal, чекбокс «Я сохранил слова отдельно», «Продолжить». Есть одна secret slot; no Debug/serialization/egui saved state. Clipboard recovery copy не предлагается по умолчанию; если explicit action оставляется из старого GUI, обязательна его текущая clipboard-history warning. Не обещать очистку renderer/OS copies. После acknowledgement phrase удаляется из core/UI buffers.

| Экран / переход | Доступное действие и boundary |
| --- | --- |
| «Открываю аккаунт…» | Close/cancel; никакой новой identity от ошибки probe. |
| Welcome → «Создаю аккаунт…» → Recovery | Create только по явной кнопке; слова в отдельном приватном экране, без запуска сети до acknowledgement. |
| Account local-ready → «Подключаюсь…» / unavailable | Контакты и verified история уже доступны; локальный render не ждёт network deadline. |
| «Приглашение готово» → «Ожидаем собеседника» | Copy link/cancel; сетевой deadline не ограничивает человеческое чтение/ожидание. |
| Exact peer/renewal decision card | Две отдельные кнопки, неизменные условия и generation; входящий replacement требует нового показа. |
| Storage/integrity/unknown-cleanup blocked | Сохранить данные, открыть объяснение, закрыть; не reset/«создать заново». |
| «Завершаю работу…» → closed / failed-close | UI остаётся отзывчивым; clean exit только после доказанного release/closure. |

Если ready commit был, но phrase/ack не получены, reopen не запускает bootstrap повторно: «Аккаунт создан, сохранение слов не подтверждено». Слова не извлекаются заново. Продолжение только через точное explicit acknowledgement, если пользователь действительно сохранил их ранее; ни fresh identity, ни удаление папки для «исправления». Existing acknowledged profile открывается без recovery screen/новых ключей. Duplicate opener показывает «Этот аккаунт уже открыт. Закройте другое окно» до network/key work.

**Пустой аккаунт.** Две основные кнопки «Пригласить собеседника» / «У меня есть приглашение». Имя — локальная подпись с текущими cap64 chars/120 UTF-8 bytes, не verified identity. Создать приглашение → одна копируемая ссылка, «Ожидаем собеседника». Не preview IDs, файлы или IP-поля. Принять ссылку → «Проверяю приглашение» / cancel; затем отдельная peer card. Ссылка `<16KiB`, адреса/parser/TLS/capability/digest проверки прежние. Invalid input не уничтожает другие контакты/маршруты. Incompatible relay — объяснённый отказ, не скрытая смена account route.

```text
Разрешить переписку с этим аккаунтом?
Имя: Борис                 (имя не подтверждает личность)
Сверьте аккаунт с собеседником по известному вам каналу.
[Показать / скопировать полный код аккаунта]
             [Не добавлять] [Разрешить переписку]
```

Full existing Account ID доступен как security detail, без новых fingerprint protocols или обязательного ручного ввода hex. Приглашённый и приглашающий каждый принимают своё точное решение. После него технический обмен автоматический. Decline/cancel адресован opaque exact subject и полному predecessor, а не имени/current contact. До irreversible signing можно отменить прежнюю pending registration существующим CancelPending; после него честно показать «Добавление не завершено / продолжить с тем же собеседником», без удаления подписанной истории или fake «контакт удалён». Partial approved=false reopen показывает saved subject с новым ticket; durable true не требует повторного согласия.

**Чат.** Enter отправляет, Shift+Enter добавляет строку; IME Enter завершает композицию. Только focused composer/свежая gesture при действующем target, без dialog overlay. Literal `/accept`, `/quit` и invite-looking text в composer — обычное сообщение, не команды. Вставка слишком длинного текста сохраняет предыдущий draft и показывает отказ; UTF-8 не режется посередине символа. Графический renderer использует plain text, clip/wrap/scroll; не интерпретирует message text как HTML/команды. Невидимые/bidi символы в именах и кодах показываются безопасно; исходные bytes сообщения не изменяются. Проверить кириллицу, emoji, RTL/combining/IME и missing-glyph fallback, не обещая наличие всех glyphs в default fonts.

Tab/Shift+Tab проходят список, Add, pending badge, composer и кнопки; стрелки в focused contact list меняют подсветку, Enter запускает тот же `begin_selection`, что и клик. Escape закрывает drawer/overlay и отзывает его presentation, но не делает decline/quit. Pending badge доступен с клавиатуры; новые approval cards не получают фокус автоматически и не принимаются ранее зажатой клавишей.

**История/входящие.** Verified local history открывается до сети и при expiry; loading/older-page/error не замораживают ввод/close. Каждая страница связана с conversation + request/page generation и проверенным opaque cursor. Поздняя страница B не рисуется в C; invalid cursor явно требует «Прочитать историю заново», без тихого reset/пропуска строк. Incoming B при выбранной C пополняет B model/badge; auto-scroll только если текущая выбранная переписка находилась у конца. Иначе «Новые сообщения». Пока не исчерпаны все backlog pages, не выдавать известный нижний предел unread за точное общее число. Нет OS notification permission/tray work.

**Состояние отправки** берётся из existing protected-intent/request lookup, не из успешного клика:

| Факт | Русский UI / действие |
| --- | --- |
| Enqueued только в app queue | «Сохраняю…», draft ещё не очищен. Это не durable ack. |
| Submission::Protected / retained intent | «Сохранено на этом устройстве». Очистить только совпавшие conversation+draft revision; новый draft не трогать. |
| Queued, event ещё отсутствует | «В очереди». Bubble keyed original request, event ID может быть None. |
| Materialized | «В локальной истории; доставка не подтверждена». Поздний event с тем же request заменяет тот же bubble. |
| Delivered | «На устройстве собеседника». Не «прочитано»; локальное открытие чата не создаёт network read receipts. |
| Unconfirmed/unknown result | «Проверяю исходную отправку». Сохранить original request/text/target; status/reconcile или permitted Retry того же request. Не создавать повтор вместо неё. |
| Known NotEnqueued/NoAdmission | «Не отправлено», draft остаётся; нет ложного sent bubble. |
| Conflict/storage/integrity error | Отдельный blocked state с сохранением данных. Не объяснять его недоступной сетью. |

Peer unavailable при действующем backend permission может оставлять локальную очередь. Собственный network-start/bind failure не обещает admission: показывать реально разрешённую backend возможность или явный отказ. Нейтральный `Unavailable` означает «операция не подтверждена», пока нет typed доказательства причины. Новые сообщения другого контакта не блокируются retained intent B; второй context той же пары учитывает действующий per-pair intent bound. Delivery возобновляется, когда оба приложения смогут связаться; после закрытия окна приложение не работает тайно в tray.

**Связь/разрешение.** Это три независимые области: local-ready, permission-current, actual data connection/route. Route badges «Напрямую / Через ретранслятор / Проверяю соединение» используют свежие данные выбранной context, а не control channel, lookup hint или наличие relay socket. Исходный authenticated sample time/instance переносится через snapshots; повторная доставка старого snapshot НЕ обновляет его возраст. После нынешних2s — checking, последний маршрут только как last observation. Permission expiry outranks connected. Отсутствие связи не доказывает, что человек выключил устройство. Ошибка signature/key/storage не downgrade в offline.

**Продление.** Expired view: история читается, send запрещён backend gate, banner «Срок разрешения истёк» + «Посмотреть новые условия». Это PrepareRenewal для точной пары. Отдельная карточка с verified peer, scope, текущими predecessor/показанными датами и «Разрешить / Отклонить». Никакого автоматического бессрочного продления или нового monthly ritual. Замена/expiry/ABA требуют нового показанного действия. Чужой контакт продолжает работу. Pending decisions доступны из постоянного badge и карточки нужного контакта; navigation/help ничего не принимают.

## Каналы, bounded projection и persistence

UI model: до8 drafts по4096 bytes + один unbound4096; nonwrapping revisions, only memory. До64 history rows/context (512 rows суммарно, максимум2MiB text payload плюс bounded metadata); virtualized scrolling/переходы к более старому окну без уничтожения backend history. IPC page limits сохраняются: MAX_HISTORY_ROWS32 и existing48KiB reply cap (реальная страница может быть меньше). Статусы coalesce в latest snapshot; history имеет до1 in-flight page/context, до8 slots. Decision offers bounded максимумом account state (до4 initial/4 renewal + recovery1), видимая actionable card одна. Это bounds application model, не обещание фиксированного размера всех OS/font/GPU caches.

Нужны **два различных acknowledgement**:

1. Presentation acknowledgement делает точный selection/decision доступным для последующей свежей gesture. Enqueue offer в event queue его не создаёт.
2. History projection acknowledgement подтверждает, что verified batch применён к правильному UI model и IDs дедуплицированы. Только после него core сохраняет observer checkpoint. Текущий `following::run` считает успешный stdout emit достаточным; заменить его на `try_send -> success` для GUI нельзя — это потеряло бы уведомление после переполнения/close. Retain batch+opaque from/to cursor до receipt, не держать Local/signer/network permit в ожидании UI. Full queue оставляет dirty bit, data owner продолжает сохранение независимо от selection; после освобождения UI читает durable history. Ordinary close дренирует применённые batches. При crash до receipt допустим replay с дедупликацией event IDs; не обещать exactly-once paint across crash.

Публичные manual history cursors и background observer positions раздельны. Applied receipt не является remote read receipt и не доказывает, что человек посмотрел на пиксели. Для измерения GUI visibility отдельно наблюдать render/Present. Не сохранять plaintext drafts/egui model автоматически: в первом outcome они volatile, это явно сообщается при закрытии непустого unsent draft. Protected intent/queue/history остаются в существующих защищённых stores. Если результат send неопределён, его проверяют как original operation, а не переносят содержимое в новый auto-send draft.

## Режимы старых профилей и migration

Startup mode выбирается до создания старых workers/panels. Новый account GUI — default; `--profile` не смешивается с legacy runtime-profile/ipc/fresh-home options. Ошибка probe не вызывает другой engine.

| Сохранённое состояние | Выбранный путь |
| --- | --- |
| Нет профиля/действительно новый допустимый destination | Welcome; explicit create, один bootstrap. Unknown nonempty folder не fresh. |
| Accepted account v2 / RuntimeContacts | AccountHost normal open, текущие four-contact semantics. |
| Supported saved single-peer v1 peer-chat, original protected network + installed fresh contexts | Явное «Открыть в новом интерфейсе; сохранить прежнюю переписку». Существующий legacy_preflight требует graceful-stop, capacity/peer/context/native binding и actual lease; retained Setup переходит через Profile::from_legacy/migrate. Обе contexts/pending IDs/keys сохраняются, старый writable opener после fence отказывает. Не выдавать эту проверку за поддержанный импорт любого v1 JSON. |
| Прерванный уже записанный v2 migration intent | Только existing exact-operation reconciliation, без второй конверсии/новых IDs. |
| Старый GUI first-dialog manual-file setup без подходящего peer-chat network/proven prerequisites | Явный separate legacy-first-dialog path, без обещания автоматической новой GUI миграции. Не создавать для него другой account/новые contexts. |
| RuntimeLaunchProfile/старый generic GUI runtime | Явный legacy-ui route с его старым typed IPC; это не account3 API. Не запускать одновременно с account mode на том же state. |
| Component5/Migrated7/unknown/corrupt/cleanup-unconfirmed | Preserve/refuse. Никакого fallback/reset/adoption или overwrite. |

Legacy UI может остаться отдельной App веткой по explicit existing arguments; normal account branch вообще не создаёт RuntimeWorker, RuntimeChangeWatcher, FreshPanel и old runtime_process. Lazy legacy initialization нужна и для предотвращения незаметного открытия default pilot directory. Raw CLI terminal поведение остаётся доступным через общий terminal adapter; совместимость не означает два параллельных coordinator implementations.

## Закрытие, ошибки и отзывчивость

Обычное X при наличии только volatile unsent drafts сначала даёт понятный discard/cancel dialog; interaction visibility отзывается, но durable sends не откатываются. При подтверждённом close (или сразу, если drafts нет) stop/revoke выполняются **на UI ingress до очереди**, eframe CancelClose оставляет окно со spinner «Завершаю работу». Нет новых действий/signing от late callback. Уже перешедшая commit boundary операция может завершиться и сохраняется; это не отмена её commit. Close worker joins existing control/following/blocking helpers, retained AccountSession finishes, pipe EOF/reap проверяются. Renderer в это время работает, не делает wait/kill/join.

`Closed` публикуется только после worker completion/join, освобождения всех Setup ownership refs и known child/job closure. Ранний `account_closed` event до возврата функции не заменяет release proof. StopReport содержит primary отдельно от cleanup, graceful/forced/reaped/EOF/helper-known/owned-descendants-empty; forced/unknown не становятся normal-clean. Поздний DTO не сохраняет lease: views/tickets не содержат Host/Setup/Client3 strong ownership. Unknown descriptor/actor остаётся blocked, без kill-by-name, force adoption или второго owner.

Windows current-process Job из `run_scoped` нельзя бездумно обернуть worker-функцией: закрытие kill-on-close Job может завершить сам GUI до показа ошибки. Один Job guard живёт на AppShell lifecycle, а не drops при worker error. Disable kill-on-close только после доказанного empty child scope; abnormal process exit/fallback остаётся abnormal и не выдаётся за graceful. Existing retained-handle cleanup bounds не растягиваются; GUI остаётся на экране до известного результата. Legacy synchronous Drop, который ждёт3s/kill на renderer, в этот путь не переносится.

Repaint — по событию через callback `egui::Context::request_repaint`, плюс следующий действительно нужный status/expiry timer. Не копировать безусловный50/200ms loop и crypto/file recheck из old draw. Layout/render обрабатывает bounded models, не IPC/DPAPI/FS/helper waits; status refresh не продлевает observation TTL. Help/diagnostics не подтверждают запросы. Ошибки локализуются по известным причинам с действием: «Не удалось проверить отправку — проверяю исходную»; «История сохранена, позиция повреждена — прочитать заново»; «Закрытие прошлого запуска не подтверждено — повторный запуск заблокирован». Технические details только по явному открытию, без слов/keys/capabilities/raw dumps.

AccessKit/labels, keyboard focus и однозначные названия кнопок используются из существующего stack. Не полагаться только на цвет. Dialog overlay не пропускает Enter в underlying composer/decision. Нормальные экраны русские, без списка внутренних protocol stages. Тема/сохранение расположения окна не должны автоматически сериализовать recovery/message state.

## Единая матрица будущей приёмки implementation

На этом этапе **ни один пункт не запускался**. Необходим полный source/image-bound GUI outcome после одного review проекта. Native/model reuse отмечается отдельно; не считать его real GUI proof.

| Проверка | Как доказать и что обязательно |
| --- | --- |
| New account / one-time recovery | Actual new eframe window + real helper; explicit save acknowledgement, redacted secret lifetime, cancel/late helper result, ready-commit without received phrase. Reopen не bootstrap/reveal/create; один identity/device. |
| Existing/duplicate/local-first | Actual same-profile open и duplicate window; duplicate refuses before network/key work. Controlled own bind/unavailable relay сохраняет verified local history/status/close; recovery same owner, без global network changes. |
| Simple invite + explicit peer consent | GUI A creates one link; B pastes it in Add panel. Обе peer cards реально показаны, explicit clicks, автоматический технический обмен; без IP/files/slash/preview IDs. Invalid/mismatched link не портит последнее состояние. |
| A–B–C account ownership | GUI A добавляет C при established B, same Root/device/files/history; no second writer/extra recovery. Contact list, both context compatibility, incoming B while C selected. Native one-owner checks reuse не заменяет этот GUI flow. |
| Actual input binding | Drive настоящие egui widgets/RawInput: B captured send→C; C selection queue full→following text; failed choice/two rapid switches/ABA; IME commit during switch; old/missing target; stale history result. Никакой записи C от B и никаких потерянных принятых операций. |
| Decisions | Actual displayed X + controlled incoming Y в обеих очередностях; pointer-down replacement, keyboard focus/repeat, read-only overlays, expiry/cancel/reopen/ABA, wrong profile/peer. Нет approval/sign/install Y без нового действия. Native production dispatcher baseline остаётся supporting evidence. |
| Durable initial gaps/lost reply | Existing actual-CAS fixtures переиспользовать source-bound; reopen именно GUI, old contact продолжает работу, exact stored subject gets fresh ticket, durable true не повторяется, full predecessor CAS/readback неизменны. |
| Durable send/offline/restart | B и C offline; GUI A имеет original request/event proofs по обеим парам, ordinary restart A, proofs ещё до peer return, затем autodelivery без нового request. Exact histories/roles и bubble request→event merge, 0 duplicates. |
| Pagination/backpressure | Long UTF-8 messages, small real page byte cap, old page arrivals after switch, full event queue/model window, partial applied batches/close. Observer cursor не двигается от mere enqueue, invalid MAC no silent reset; exact background notifications ordinary-run, bounded replay across interruption. |
| Per-contact expiry/renewal | Genuine expiry with readable GUI history, send refuses without false queued ack; exact terms/explicit approve-decline, B stays usable during C renewal. Не ускорять часы/не вводить другой permission policy. |
| Message semantics | Protected/Queued/Materialized/Delivered/Unknown/NoAdmission визуально различны; device ack не read status, generic Unavailable не fake offline, retry same original. Literal `/quit`/`/accept` в composer — message payload. |
| Rendering/accessibility | Actual window screenshots/interaction for empty/loading/decision/history/error/close and long Cyrillic/emoji/RTL/IME, scale/narrow layout, focus-only keyboard and visible secondary context. Synthetic view scenes проверяют rendering в своём scope, не crypto/network. |
| Responsive close/lifecycle | X/EOF-equivalent/app cancel при helper/network/query/full queue; UI продолжает frames; stop bypasses queue. Actual runtime/helper handles, EOF/reaped/empty job + lease release; second opener после clean close allowed, unknown cleanup blocked. Observe forced cases as failed, no cleanup weakening. |
| Comparable local performance | Established GUI A↔B send ingress→receiver message **render/Present**, one driver monotonic clock,62-or-more comparable samples; p95<500ms/max2000ms. Connection time, first-after-idle, background badge and close отдельно. `update()` return/stdout/model apply не выдавать за visible paint. Старый terminal432.9/1611.9 не current GUI результат. |
| UI responsiveness/idle | Record actual input/navigation/drag feedback and frame/CPU under deliberate slow FS/crypto/IPC. No synchronous blocking in update; event-driven idle. Старый CS4 p95100/max250ms — diagnostic proposal для local interaction, не уже принятый message gate и не новый1s контракт. |
| Ordinary terminal regression/packaging | После extraction прежний public CLI flow/JSONL и relevant native binding/cleanup checks; fixed stable Rust harness names, compile-only then stable runner, Idle/jobs1. Four EXEs/manifest/portable profile path, no archived-helper edits. |
| Physical boundaries | Same-PC GUI не LAN/NAT. Для later PC↔B — свежий source/image-bound kit и ordinary interactive context; прежние frozen kits/receiver pins не разрешают new GUI images. Different-network — отдельный реальный switch пользователя. Новый GUI listener EXE может потребовать одно согласованное firewall подтверждение: стабильный путь сохраняется далее, автоматически правила не меняются. |

Из [CS3 contract](E:/AI-Projects/kilogram-p2p-messenger/ai-docs/tasks/clean-start-cs3-desktop-contract.md) сохраняются bounded secret consumption, file-lock ownership и честные legacy/migration границы. Его manual artifact exchange и single-peer limitations не являются новым UX/architecture. [CS4 responsiveness proposal](E:/AI-Projects/kilogram-p2p-messenger/ai-docs/tasks/clean-start-cs4-1c-gui-responsiveness-proposal.md) полезен как source-backed риск render-path IO, а не доказанная причина desktop stutter/выполненная оптимизация. Текущая продуктовая цель — familiar Telegram-like layout с честными P2P/E2EE состояниями; groups/channels/attachments, contextual pseudonyms/unlinkability, account deletion, encrypted draft persistence, automatic standing-consent renewal и OS integration остаются вне этого GUI outcome.

После принятия — один полный implementation/check/kit outcome по этому контракту. Сейчас публикация design и любые продуктовые действия ожидают архитектурного review.
