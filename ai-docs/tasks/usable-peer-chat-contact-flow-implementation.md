# Завершённое добавление собеседника

2026-12-03. Кандидат на review, база `7cd40ed617e0a9df9c617bb66b540cfa21d45c3a`.
Локальный результат: **PASS_CONTACT_FLOW_BACKGROUND_REVISION02**. Реализация не опубликована.


## Revision02: замечания R1/R2 закрыты

Review01 был возвращён, а не принят к публикации. Его frozen17, все 2155 evidence
hashes и прежние failures сохранены без изменения. Текущий whole scope —18 файлов.

**R1.** `ContactView::setup_label` теперь явно является сводкой основной
переписки. Открытый chat вызывает `conversation_label` с тем точным
`ConversationView`, который найден по выбранному контексту. У него свои
freshness/permission/queue/connected/route facts; primary не подставляется за
secondary. У видимой дополнительной истории roster помечает сводку «Основная».
Backend selection/admission и сами контексты не изменены.

`contact-flow-render-red-02` исполнил настоящий `AccountDesktopApp::chat` на egui
с реальным owner и непридуманными opaque bindings, но управляемыми observations
и выбранным presentation key. На старом коде выбранный secondary без свежего
наблюдения получил primary Direct. Raw Galley/text assertion упал именно на этом,
actual owner закрылся нормально. `contact-flow-render-green-03` — current-source
**1 PASS /7 rendered cases**, clean nonforced Job: primary Direct, secondary stale,
uninitialized, Relay, offline queue, expired и переключение обратно. Это actual
formatter/layout, не GPU или физическое соединение с разными маршрутами.
Current background GUI дополнительно переключает обе переписки настоящими
sidebar widgets; обе реально истекли, различие маршрутов здесь не выдумывается.

**R2.** Permission label теперь говорит только об истечении/недоступности
разрешения и локальной истории. Он не знает и не обещает draft ACK. Существующий
точный индикатор revision/ACK, запись, retry, Back и explicit-unsaved не менялись.
Private qualification получил только описательные `selected_setup_status` и
`drafts[].status`, без новых команд или business path.

`gui-public-contact-flow-04` проверяет реально истёкший D с новой правкой под
существующим bounded read-only `ComposerReadLock`: ACK отсутствует, на GPU видно
«Сохраняю черновик…», expiry region не обещает сохранение. Ошибка закрытия и Back
сохраняют правку; после снятия блокировки запись подтверждена обычным retry.
Исходный synthetic body затем явно восстановлен обычными edit/ACK действиями.

Тот же current image открывает на месте уже-Ready повреждённый C, чьё signed
permission также реально истекло. История1 проверена; новая правка только в окне,
Send отключён, expiry header не утверждает её сохранение. Проверены ошибка
закрытия, Back, свежий выбор того же контекста/точная история и явный unsaved exit.
Ciphertext и header этого C не изменились; reset/копирования DB/ключей нет.

Дополнительные revision failures сохранены: render-red01 — test import compile
failure/NOT_EXERCISED; render-red02 — указанный осмысленный old-production FAIL;
render-green01/02, revision-build01 и revision-native-green01 имеют successful
compiler/test exit, но FAILED aggregate из-за owned VCTIP. Их cached successors
render-green03/build02/native-green02 подтверждены clean, без переоценки failures.

`gui-public-contact-flow-03` остаётся FAILED: тест ошибочно требовал сохранения
старого выбранного viewport после Back. Начало закрытия намеренно отзывает target;
raw сохранял unbound viewport, bound draft и history model. Последующее cleanup F
не смогло записать недоступный composer, и внешний Job принудительно завершил его
own GUI/owner/conhost; empty Job доказан. Это не normal clean/expected-crash PASS.
В driver исправлено только ожидание: fresh ordinary selection перед чтением
истории. Перед04 подтверждены closure/unused images; ordinary same-profile F
reopen прошёл без adoption/reset, история подтверждена. Все восемь closures04
обычные и nonforced, включая явно несохранённый новый synthetic текст F.

## Что изменилось для человека

После сохранения точного решения его карточка закрывается. Приглашение продолжается
без повторного подтверждения, новой ссылки или нового аккаунта. Под контактом и в
переписке показано, что требуется дальше: своё решение, ответ собеседника,
завершение защищённого обмена, подготовка локальной переписки, готовая очередь,
наблюдаемое соединение либо истёкшее разрешение. Другой контакт продолжает работать
во время ожидания. Готовность очереди не приравнена к наличию соединения или
подтверждению отдельной отправки.

Открытый контакт без готового контекста не получает адресат для текста автоматически.
Явный переход «Без адресата» также не выглядит выбранной прежней перепиской. Текст
не переносится, не очищается и не отправляется от изменения карточки или статуса.

## Установленная причина и граница baseline

В `desktop/session.rs::AppHandle::view` уже была проверка актуальности предложенного
ticket через `try_offer`. Поэтому обычная карточка, чей ticket был потреблён
показанным `/accept`, не подтверждена как источник старых наблюдений. Естественный
old-image background baseline `gui-public-contact-flow-baseline-01` прошёл, но
узкую устаревшую карточку **не воспроизвёл**. Это не переоценка исторических отказов.

Реальный оставшийся промежуток находится в `account/display.rs::add_contact`:
получатель сначала явно принимает проверенное приглашение, затем durable Register
создаёт `approved=false`, загружает Local с initial approval, и отдельный `approve`
сохраняет уже принятое решение. Между Register и approve producer мог опубликовать
ещё не потреблённый initial ticket. Прежний `show_initial_for` не отзывал его после
того, как Local.approval становился None.

`contact-flow-native-red-01` упражняет настоящий producer, retained owner,
current-user DPAPI и durable CAS с управляемой расстановкой этого интервала.
Человеческое принятие предварительного приглашения в этой проверке **моделируется**;
Register/approve и дальнейший dispatcher настоящие. На старой production boundary:
`card=true offered=true local_pending=false actual_durable_approved=true`, затем
осмысленный отказ `Completed joiner preview left its unconsumed initial card available`.
Это воспроизведение допустимого interleaving, а не утверждение о причине каждого
прошлого GUI/полевого сбоя.

## Коррекция и инварианты

- `account/display.rs::show_initial_for` наблюдает актуальный Pair/Local под его
  mutex, проверяет membership того же Arc и сохраняет владение до публикации.
  Busy/неуспешный try-lock не означает отсутствие решения. Тот же полный subject
  сохраняет ticket при техническом продвижении. Завершение, замена или доказанное
  отсутствие контакта позволяют убрать только его прежнее предложение.
- `decision.rs::Prompts::retire_initial` действует только на exact Arc initial
  `/accept`, не затрагивает reserved/modal, successor, renewal или иной subject.
  Нет принудительного consume, изменения generation, сокращённого authority check
  или автоматического одобрения. Старые queued/acquired действия всё ещё проходят
  неизменный locked backend subject/CAS gate и отказываются.
- Facade связывает initial projection с relationship только для представления.
  `ContactSetup` и `focused_contact` не предоставляют разрешения, адресата или
  дополнительных команд. Точный immutable decision/selection остаётся на ingress.
- Начальное состояние берётся из Local: сохранённое account approval, реальная
  готовность, принятый и проверенный consent proposal/final. Route/queue labels
  требуют текущей permission и свежего runtime observation (менее двух секунд).
  Отсутствие свежего наблюдения даёт «Проверяю…», а не выдуманный offline/direct.
- Уже approved контакт не получает снова кнопку отмены неподтверждённого
  приглашения. Авторизующий отказ cancel/approve в хранилище не изменён.
- GUI и private qualification snapshot получили только статусы/association.
  Нового HTTP/LAN API, business path, schema, wire, crypto или локального формата нет.

## Точечные проверки

`contact-flow-revision-native-green-02`: **6 PASS**, actual stable test harness, clean Job,
неизменные 654 source inputs и четыре текущих product image. Два теста выполняют
настоящие owner/CAS/producer/ingress transitions; остальные явно разделяют
facade/model/status и существующую real saved-pair signed renewal fixture.

1. Register-before-approve: busy и same subject сохранены; после durable approval
   старое предложение исчезает. Уже acquired и queued old actions отказываются;
   consent/sign/install не появляется.
2. Реальная отмена и same-label/new-relationship replacement: прежнее действие
   не достигает approval persistence, новая точная показанная команда принимается.
3. Facade: busy observation, successor, unrelated contact, тот же subject,
   свежий ticket после замены; selection не переносится.
4. Reserved preview и read-only observation не подтверждаются и не отзываются.
5. Готовность новой переписки, offline queue, freshness, route и expiry различены
   на явных model inputs; этот тест не выдаётся за сетевую квалификацию.
6. Retirement initial не потребляет настоящий сохранённый signed renewal subject;
   `/help` и `/status` не одобряют и не устанавливают разрешение.

Новый executable дополнительно сохранён в `contact-flow-revision-native-artifacts-01`.
Native запуск: свежая evidence через `contact-flow-tools-03/native.ps1`,
`-Package kilogram-cli -Filter contact_flow_`; wrapper компилирует без запуска
Cargo hash image и использует `scripts/run-cargo-tests-stable.ps1`.

## Текущий настоящий background GUI

`gui-public-contact-flow-04`: **PASS**, offscreen private stdin/stdout, реальные
egui widgets/GPU. Восемь поколений GUI/owner, 1507 native-unfocused frames, пять
сохранённых GPU readback. Все восемь владельцев завершены штатно с
EOF/join/lease release и empty nonforced Jobs; семь подтверждённых flush и
один явно выбранный выход без сохранения при уже недоступном Ready composer.

- Одна A–B связь, затем A приглашает C. C явно принимает preview; A откладывает
  своё решение. У C карточки больше нет, показан peer-reply wait. C закрывается
  и открывает тот же профиль/аккаунт/приглашение с прежним черновиком.
- B доставляет A сообщение во время неразрешённого C. Одинаковый текст в трёх
  разных bound/unbound drafts не переносится между контактами.
- B закрывается. A отправляет сохранённый B draft в очередь, проверяет exact
  request/event/text/role в authenticated history; затем перезапускается.
  Второе A-local доказательство того же original сохранено **до Breturn**:
  monotonic ticks `570691.3318473 < 570698.2544489 < 570698.5204994`.
  После возвращения B тот же original доставляется автоматически один раз.
- A принимает свежий точный запрос C после своего reopen, без новой ссылки.
  C draft всё ещё не отправлен автоматически; явная отправка и ответ проходят.
  B остаётся рабочим. Итог: equal AB4/AC2, шесть unique request/event IDs,
  шесть unique role-correct incoming notifications из raw history-applied.
- Две отмены одинаковой подписи контакта имеют разные relationship; несвязанный
  защищённый текст сохранён.
- Текущий image открывает уже закрытый synthetic D fixture с реально истёкшим
  signed permission: прежняя история1 и сохранённый draft доступны, send запрещён,
  автоматического renewal нет. Явный unbound не выглядит адресованным этому peer.
  Fixture открыт на месте, без копирования DB/ключей или изменения часов.

`contact-flow-revision-verification-01` независимо от сценария вновь сверяет raw frames,
history/notification IDs, causal ordering до Breturn, closures, sources/images,
kit, старые доказательства и foreign. Снимки просмотрены; PNG в
`contact-flow-revision-visual-01` являются pixel-identical format conversion PPM.

Воспроизводимая focused команда (fresh evidence обязателен):

```powershell
pwsh -NoProfile -File scripts/test-peer-chat-desktop.ps1 `
  -Exe E:/AI-Projects/kilogram-p2p-messenger/.tmp/usable-peer-chat/gui-bin/kilogram-windows.exe `
  -Evidence E:/AI-Projects/kilogram-p2p-messenger/.tmp/usable-peer-chat/gui-public-contact-flow-NEXT `
  -ContactFlow -Background
```

Wrapper ограничивает work/whole 1500/1560 секунд, active1440. Он требует свободный
собственный stable image, pinning и обычное закрытие. Это isolated focused mode:
нового p95 измерения нет, full62 не запускался. Нужен прежний сохранённый closed D
fixture; это локальная квалификация разработчика, не команда для личного профиля.

## Сохранённые отказы и reuse

- `contact-flow-native-red-01`: ожидаемый functional baseline FAIL; отдельно
  compile-owned VCTIP потребовал guarded cleanup. Это не clean test PASS.
- `contact-flow-native-green-01`: raw6 PASS, но aggregate FAILED из-за собственного
  compile-owned VCTIP. Повтор green02 тот же test executable, но уже clean.
- `contact-flow-build-01/02`: compiler exit0/source unchanged, aggregate FAILED
  из-за owned VCTIP. Build02 содержит последний GUI polish; unchanged cached
  build03 даёт те же четыре hash с empty nonforced Job. Idle/jobs1 сохранены.
- `gui-public-contact-flow-01`: FAILED checker expectation. После Materialized
  `send_recovery.rs::reconcile` удаляет accepted intent: runtime history/outbox
  владеет доставкой, а volatile old-window pending panel после reopen не обязана
  возвращаться. Проверка ошибочно требовала её. Raw failure и clean closure всех
  actors сохранены. Исправлен только checker: обязательны exact original history
  до Breturn и последующая once-only delivery того же request/event. Product не
  менялся для получения PASS02.
- Sandbox-only CIM preflight отказал до любых replacements; та же read-only guard
  проверена в разрешённом NativeToken. Неверный marker в source reader и его
  последующая ошибка от known-mutable target сохранены отдельно; это reader errors.

`contact-flow-revision-relations-01` доказывает неизменность всех 33 first-dialog файлов,
основной storage/authority/Recovery и 22 точных production spans: GUI receive,
send/receipts, close/flush, decision/add controls; facade ingress/decision/history;
backend add/approve. Повтор широкой storage/crypto/перф-кампании не выполнялся.
Прежний protected-drafts full03 остаётся prior-image proof AB69/AC5,74 notifications,
p95 397.915/max436.242 мс. Это не новые результаты текущего image и не физический LAN.

Проверены 4912 прежних immutable inventory files; четыре прежних product EXE
сохранены с exact hashes в `contact-flow-stage-01/prior-images`.
**Ограничение сохранности одного старого артефакта:** previous stable test alias
`target/verification-scale/deps/kilogram-cli-lib-kilogram_cli-tests.exe` был штатно
заменён compile/stable runner без предварительного byte backup. Старый recorded hash
`d2e72472…5f1ef9`, raw receipts и полные source bodies сохранены; наличие старых EXE
bytes не заявляется. Первый contact-flow executable `6e21ad1e…c066e0` и все последующие referenced
aliases сохранены перед заменой; текущий CLI harness `3dcda0f1…f19bfe` также
архивирован. Утраченный старый d2 не пересобирался и original bytes не подменялись.
Первый verifier справедливо обнаружил этот target drift; старый inventory не изменялся.

## Кандидат и границы

Revision-build02: GUI `f7e0ec28e05233e037d01ba151fd86695c2d6a7f89298921562eb730e5dc1428`,
CLI `02d3fe682f097446258d25bf590b7aef2a3150f8272f0c45ee030bb150865d63`,
peer `cfb3143819ebb8dc276e5e70595e366741fc9120af8be606f90aa43164aca1b2`,
bootstrap `5c307741f1fd8f87c70069628acd1a1e67222b381396d23439579169ffaa1b53`.

Portable candidate: `.tmp/usable-peer-chat/gui-kit-contact-flow-02/Kilogram-Desktop.zip`,
SHA256 `17ef3b061ff6d734c85df93ea1071bc0697df508bd21dc20ef3fbd4b40f3b7e2`.
ZIP содержит только четыре static app EXE, обычный Start-Kilogram.cmd, русский README
и manifest. Ключей, аккаунтов или истории в нём нет. kit07/его handoff и прежний
protected-drafts kit02 не менялись. 4452 CURRENT foreign/root files сохранены,
индекс пуст, own gui-bin процессов после сценария нет.

Никаких B/SSH/CU/global input/clipboard/personal/installed операций или изменений настроек Windows,
новых Task/служб/автозапуска/сетевых правил не было. Physical LAN/NAT,
native OS keyboard/IME/DWM, новый latency percentile, power-loss и полный Clippy
этим результатом не квалифицированы. Personal same-profile update остаётся отложен.
Следующий шаг — whole review; implementation commit/push до приёмки не выполнен.
