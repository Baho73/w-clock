# Google Календарь в W-Clock: настройка Windows и приёмка

Документ описывает OAuth 2.0 Desktop-клиент для Windows, хранение настроек вне
репозитория (без ключей в проекте), автономную проверку на фикстурах и ручную
приёмку. Реальный вход, сеть и нативный интерфейс в автотестах не проверяются —
они перечислены в разделе 6.

## 1. OAuth Desktop-клиент Google

1. В Google Cloud Console создайте проект (или выберите свой).
2. **APIs & Services → Library → Google Calendar API → Enable.**
3. **OAuth consent screen**: тип пользователей External (для личного аккаунта)
   или Internal (для Google Workspace). Заполните название и контакт. Пока
   приложение в Testing, добавьте нужные Google-аккаунты в Test users.
4. **Data access → Add or remove scopes** — добавить ровно эти scope:

```text
openid
https://www.googleapis.com/auth/calendar.calendarlist.readonly
https://www.googleapis.com/auth/calendar.events.readonly
```

5. **Credentials → Create credentials → OAuth client ID → Application type
   Desktop app.** Скачайте JSON. У него должен быть корень `installed`;
   вариант `web` приложение отклоняет. Значения auth/token URI из JSON не
   используются: приложение ходит только на фиксированные HTTPS-адреса Google.

Запрашиваются только три scope выше. Другой набор разрешений не принимается.
Запись в Google не запрашивается: доступ только на чтение списка календарей и
событий. Client secret из JSON — секрет; не коммитьте его, не вставляйте в
чаты, журналы и задачи.

## 2. Путь конфигурации вне репозитория

Основной способ — кнопка **«Выбрать JSON клиента…»** на странице **Google** (в
менеджере календарей). Она одна открывает системный диалог выбора файла с
`OFN_NOCHANGEDIR`; вход Google, открытие страницы и переключение вкладок файловый
диалог не открывают.

1. Скачайте JSON OAuth-клиента типа Desktop (корень `installed`) — раздел 1.
2. Откройте **Календари → Подключить Google…** и на странице Google нажмите
   **«Выбрать JSON клиента…»**.
3. Приложение ограниченно прочитает выбранный файл, проверит, что это Desktop
   JSON с `client_id` и `client_secret`, и только после этого атомарно заменит
   сохранённый путь. Отмена, ошибка чтения или неверный JSON оставляют прежний
   путь нетронутым.
4. Запоминается **только абсолютный путь**:
   `%LOCALAPPDATA%\w-clock\google-client-path.json`. Сам JSON не копируется,
   переменные окружения не меняются; в репозитории не должно быть ни JSON, ни
   `client_id`, ни `client_secret`.
5. После сохранения нажмите **«Подключить Google…»** — браузер откроется по этой
   явной команде. Первый вход после выбора работает без перезапуска. Если в
   текущем запуске уже был загружен другой клиент, приложение попросит
   перезапустить W-Clock.

Допускается только абсолютный локальный путь на диске: UNC (`\\server\share`),
пути устройств (`\\?\`, `\\.\`) и зарезервированные имена (`CON`, `NUL`, `COM1`…)
отклоняются. Сохранённый путь читается ограниченно и предпочтительнее переменной
окружения.

Совместимость: если кнопкой путь ещё не выбран, принимается прежняя переменная
**`W_CLOCK_GOOGLE_CLIENT_FILE`** (тоже только абсолютный локальный путь). Явно
сохранённый путь всегда предпочтительнее. Если настройки нет или файл неверен,
сообщение указывает на кнопку **«Выбрать JSON клиента…»**, а не требует env;
Яндекс и локальные расписания продолжают работать.


## 3. Подключение в приложении

В менеджере постоянные вкладки **Яндекс** и **Google**: на каждой только её
аккаунты, форма входа, выбор календаря и сообщения; «Оформление» общее.
Вкладка не запускает вход: Google-login начинается только кнопкой
«Подключить Google…» (или пунктом меню), а уже идущую попытку можно отменить
и после возврата на вкладку. Пункт меню **Подключить Яндекс…** открывает
страницу Яндекса. Уход с вкладки снимает незавершённое подтверждение
отключения аккаунта.

1. ПКМ по часам → **Календари → Подключить Google…**. Менеджер откроется на
   вкладке **Google** (а уже открытое окно переключится на неё), затем — по
   этой явной команде — запустится системный браузер. Если JSON клиента ещё не
   выбран, сначала нажмите **«Выбрать JSON клиента…»** и укажите JSON Desktop
   из Google Cloud, затем нажмите **«Подключить Google…»**.
2. В браузере выберите аккаунт и подтвердите ровно три разрешения выше.
   Приложение слушает одноразовый локальный callback на `127.0.0.1` (свободный
   порт), проверяет `state` и PKCE S256; `sub` берётся из HTTPS UserInfo, а не
   из непроверенного id_token. Тайм-аут ожидания — 10 минут.
3. После возврата аккаунт появится в списке как «Google-аккаунт №…». Поле
   пароля Google в диалоге отсутствует. Закрытие диалога во время входа
   отменяет попытку; поздний ответ не показывается и не создаёт аккаунт.
4. Повторите **Календари → Подключить Google…** для второго аккаунта. Вход
   тем же `sub` не создаёт дубль. Выбор календаря и видимость его кольца —
   отдельные переключатели; можно выбирать несколько календарей в аккаунте.
5. Отдельно для каждого аккаунта доступны пауза автообновления, ручное
   обновление и период от 1 минуты до суток (по умолчанию 5 минут).
   Отключение аккаунта после подтверждения удаляет только его локальную копию
   и токены; разрешение в Google при этом не отзывается.

Хранение: `%LOCALAPPDATA%\w-clock\calendar-vault.bin` — один конверт DPAPI
CurrentUser для Яндекс- и Google-веток (токены, снимки, стили). Локальные
расписания лежат отдельно в `%LOCALAPPDATA%\w-clock\schedules.json`; календарь
их не переписывает. В журналах, `Debug`, экспорте и пользовательских
сообщениях нет токенов, URL входа и названий/времени встреч.

## 4. Воспроизводимая автономная проверка

Фикстуры не ходят в сеть и не используют реальные аккаунты; DPAPI-конверт
временный. Команда из корня репозитория:

```powershell
$env:Path = "D:/msys64/mingw64/bin;$env:Path"
$env:CARGO_TARGET_DIR = "D:/Python/w-clock/target/fix172"
$env:CARGO_NET_OFFLINE = "true"
Set-Location D:/Python/w-clock
cargo test --locked
```

Только два новых сквозных теста T-008 (и пересоздание кадров):

```powershell
cargo test --locked google_acceptance_ -- --nocapture
```

Тесты:

- `google_acceptance_mixed_frame_styles_tooltip_visibility_restart_demo_and_schedule_bytes`
  — один общий кадр: 2 Google-аккаунта (`sub` различны), Яндекс и 2 локальных
  кольца; 708 px при gap 3 и трёх разных стилях; tooltip каждого кольца
  строится из того же `layout` + проекции (все совпадающие встречи, календарь,
  время 12:00–13:00, отсчёт 30 мин); скрытие одного Google → 4 кольца и
  690 px; возврат байт-в-байт; временный DPAPI-файл не содержит фикстурных
  секретов/текстов; рестарт с `google: None` и поставленным на паузу Яндексом
  не делает запросов и даёт тот же кадр и возраст копии 120 с; `--demo` не
  читает конверт, не запускает bridge и рисует изолированный циферблат 640 px;
  `schedules.json` и список расписаний не изменились побайтно.
- `google_acceptance_mixed_partial_failure_and_one_google_revocation_keep_other_rings`
  — временный сбой чтения событий одного Google сохраняет его старую копию и
  не двигает `last_full_success` аккаунта; два 401 после общего refresh
  переводят только этот Google в `LoginRequired` и скрывают только его кольцо;
  второй Google и Яндекс в том же тике успешны и остаются в кадре и tooltip.

Кадры создаются тестом в `target/acceptance/` (путь от корня репозитория):

| Файл | Размер | Что видно |
|---|---|---|
| `google-01-mixed-five-rings.png` | 708×708 | 2 локальных + Яндекс + Google One (синий, толщина 6) + Google Two (розовый, толщина 3), gap 3 |
| `google-02-google-one-hidden.png` | 690×690 | скрыт только Google One; 4 кольца, остальные не сжаты |
| `google-03-after-offline-restart.png` | 708×708 | после рестарта без запросов; байты совпадают с кадром 01 |
| `google-04-demo-without-access.png` | 640×640 | `--demo`: без календаря и локальных колец, изолированный базовый циферблат |
| `google-05-partial-failure-old-copy.png` | 696×696 | частичный сбой: старые 5 колец на месте (оформление по умолчанию) |
| `google-06-google-one-revoked.png` | 684×684 | отзыв только Google One: 4 кольца (Яндекс и Google Two остаются) |

Кадры детерминированы по ручным часам (пн 28.12.2026, 12:30:45 МСК), фикстурам
и системному шрифту; PNG пишется напрямую из реального `Presentation`
(BGRA → RGBA с раскрытием premultiplied alpha).

## 5. Где уже покрыты пограничные случаи

Имена ниже — точные имена функций `#[test]`; для запуска подходит
`cargo test --locked <имя>`. Повторно сценарии не дублировались.

| Что | Тесты |
|---|---|
| Вход, state/PKCE, отмена | `full_login_uses_pkce_exchanges_code_and_verifies_sub_via_userinfo`, `access_denied_and_wrong_state_never_reach_the_token_endpoint`, `google_login_runs_one_held_worker_and_reports_a_secret_free_receipt`, `google_cancel_login_sets_cancelled_and_ignores_the_late_tokens`, `google_login_handle_cancels_synchronously_before_the_owner_accepts_it`, `closing_the_dialog_during_login_cancels_its_attempt_and_silences_late_receipts`, `google_login_cancel_is_synchronous_only_for_this_window_generation` |
| Квота, 429/503, Retry-After | `google_rate_limit_backoff_with_retry_after_is_not_bypassed_by_manual_refresh`, `google_oauth_429_503_retry_after_is_passed_to_the_account_backoff`, `http_failures_are_classified_and_quota_is_not_access_loss`, `rate_limits_double_from_one_to_sixty_minutes_and_reset_after_a_full_success` |
| Частичный сбой и пустой успех | новые тесты T-008, `google_partial_failure_keeps_other_snapshots_and_does_not_advance_full_success`, `google_empty_success_clears_the_ring_but_keeps_an_empty_snapshot`, `google_write_failures_never_publish_a_new_success_and_rights_loss_still_hides` |
| Отзыв, 401, invalid_grant | `google_second_401_after_the_shared_refresh_requires_login_and_hides_snapshots`, `google_invalid_grant_requires_login_and_clears_snapshots`, `google_401_uses_one_shared_refresh_and_retries_with_the_new_access_token`, `google_rotation_pending_keeps_the_accepted_copy_visible_and_access_loss_hides_it`, `google_sign_out_hides_tokens_and_snapshots_and_late_answers_are_ignored`, `google_late_401_after_deselect_does_not_refresh_or_require_login` |
| Поздний ответ | `google_late_answers_after_disconnect_and_same_sub_relogin_are_ignored`, `google_deselect_during_an_in_flight_answer_does_not_restore_the_calendar`, `google_zone_change_and_wake_discard_in_flight_answers`, `google_shutdown_cancels_a_pending_login_and_late_tokens_are_ignored`, `google_sign_out_hides_tokens_and_snapshots_and_late_answers_are_ignored` |
| Смена недели и зоны | `google_zone_change_and_wake_discard_in_flight_answers`, `a_changed_week_or_zone_version_invalidates_an_inflight_answer`, `a_new_week_hides_the_previous_week_projection_even_with_the_old_view`, `google_connect_lists_calendars_selects_and_publishes_only_visible_current_week`, `snapshots_are_bound_to_the_week_zone_and_utc_boundaries` |
| DST | `google_utc_date_dst_spans_are_clipped_and_portable`, `dst_week_uses_its_real_utc_boundaries`, `fall_back_keeps_two_hours_by_offset_and_never_duplicates_a_split_instance`, `spring_forward_gap_has_no_arc_and_splits_offsets`, `fall_back_lists_both_copies_with_distinct_offsets_and_own_countdowns`, `dst_weeks_in_new_york_are_167_and_169_real_hours`, `verified_new_york_dst_weeks_keep_their_167_and_169_hour_boundaries` |
| Пробуждение | `google_zone_change_and_wake_discard_in_flight_answers`, `google_zone_change_and_wake_invalidate_a_pending_login_and_cancel_it`, `resume_and_time_change_are_clock_refresh_messages`, `both_handled_resume_power_messages_return_true`, `resume_and_time_change_paths_read_the_source_and_replan_from_fresh_time` |
| Перезапуск без сети | новые тесты T-008, `google_restart_restores_the_snapshot_without_network_and_shows_its_age`, `windows_end_to_end_two_accounts_frame_tooltip_revocation_disconnect_restart_and_demo`, `google_unavailable_settings_keep_tokens_and_snapshots_and_recover_after_restart` |
| Защищённое хранение | `google_account_settings_styles_and_snapshot_round_trip_through_one_dpapi_envelope`, `mixed_yandex_and_google_state_survive_restart_and_cross_writes`, `debug_and_yandex_export_never_contain_google_tokens_or_event_text`, `dpapi_round_trips_fake_secret_bytes_for_the_current_user`, `dpapi_reports_tampered_or_foreign_ciphertext` |
| Демо без доступа | новые тесты T-008, `windows_end_to_end_two_accounts_frame_tooltip_revocation_disconnect_restart_and_demo`, `demo_startup_does_not_resolve_or_read_user_storage`, `demo_never_starts_the_calendar_bridge`, `demo_clock_has_no_rings_and_ignores_saved_or_previewed_schedules` |
| Неизменность расписаний побайтно | новые тесты T-008, `windows_end_to_end_two_accounts_frame_tooltip_revocation_disconnect_restart_and_demo` |
| Независимость аккаунтов | новые тесты T-008, `google_accounts_are_independent_and_manual_requests_coalesce`, `google_pause_interval_manual_refresh_and_copy_age_are_independent`, `accounts_are_independent_and_a_rate_limit_of_one_does_not_touch_the_other` |
| Смешанное оформление, tooltip, геометрия | новые тесты T-008, `google_rings_join_one_shared_stack_and_all_intersections_come_from_the_same_projection`, `t006_mixed_ring_frame_geometry_holds_across_counts_gaps_thicknesses_scales_and_placements`, `t006_hidden_middle_disabled_and_empty_rings_take_no_space_in_the_one_stack`, `t006_overflow_keeps_the_previous_admissible_frame_and_revoked_google_data_stays_hidden` |

## 6. Ручная приёмка и что НЕ проверено автоматически

Автотесты не запускают приложение и не обращаются к реальному профилю. Ниже —
обязательная ручная проверка на своём аккаунте (разрешение владельца нужно):

- [ ] Открыть менеджер календарей: видны постоянные вкладки **Яндекс** и
      **Google**; на каждой только её аккаунты, поля входа, выбор и сообщения.
      Переключение вкладки не запускает вход и файловый диалог, а идущую
      попытку входа можно отменить после возврата на вкладку. «Оформление»
      общее. Уход с вкладки снимает подтверждение отключения аккаунта.
- [ ] На странице Google нажать **«Выбрать JSON клиента…»** и выбрать JSON
      OAuth-клиента Desktop из Google Cloud. Убедиться: JSON не скопирован и не
      виден в `git status`; сохранён только абсолютный путь в
      `%LOCALAPPDATA%\w-clock\google-client-path.json`; переменные окружения не
      менялись. Затем нажать **«Подключить Google…»** — браузер открывается
      только по этой команде. Первый вход после выбора работает без перезапуска.
- [ ] Отмена в диалоге выбора, веб-JSON и нечитаемый файл оставляют прежний
      сохранённый путь; ошибка не показывает путь/секреты. Замена уже
      загруженного клиента ясно просит перезапустить W-Clock.
- [ ] Без настройки сообщение указывает на кнопку «Выбрать JSON клиента…», а не
      требует переменную окружения. Старая `W_CLOCK_GOOGLE_CLIENT_FILE` работает
      только как запасной вариант, если путь кнопкой ещё не выбран.
- [ ] ПКМ → **Календари → Подключить Google…** → войти; убедиться, что запрошены
      ровно 3 scope; вернуться в W-Clock. Повторить **Подключить Google…** и
      закрыть диалог до входа — аккаунт не добавился. Повторный вход того же
      аккаунта не даёт дубля. Enter на Google-странице не запускает Яндекс-вход
      (и наоборот); прокрутка вниз сбрасывается к верху при смене вкладки и
      повторном открытии меню.
- [ ] Подключить второй Google-аккаунт и Яндекс; выбрать календари; убедиться,
      что 2 Google-кольца, Яндекс-кольцо и локальные кольца в одном кадре,
      без разделителя. Скрыть один Google — остальные не сжимаются; вернуть.
- [ ] Навести на каждое кольцо в общий момент: видны все пересекающиеся встречи,
      название календаря, время и отсчёт. Проверить две встречи с одинаковым
      временем в одном календаре.
- [ ] Задать разный цвет/толщину (1–8) и общий зазор (0–8); предпросмотр,
      отмена, сохранение; перезапустить приложение — значения сохранились.
- [ ] Поставить паузу одному Google и подождать больше периода (5 мин): его
      копия осталась, автообновления нет; второй аккаунт обновляется; ручное
      обновление срабатывает. Снять паузу.
- [ ] Отключить сеть, нажать обновить: ошибка временная, старые кольца и
      возраст копии видны. Перезапустить без сети: кольца восстановились из
      DPAPI-копии. Включить сеть — догрузились.
- [ ] В настройках Google-аккаунта отозвать доступ приложения (Third-party
      apps / Connections): после следующего обновления аккаунт скрыт, просит
      войти; остальные аккаунты, Яндекс и локальные кольца на месте. Войти
      заново — кольцо вернулось.
- [ ] Отключить один Google-аккаунт в менеджере (подтвердить): остальные
      данные целы; локальные расписания не изменились.
- [ ] Запустить `w-clock.exe --demo` после реальных данных: нет календарных
      и локальных колец, циферблат 640 px, `calendar-vault.bin` не меняется.
- [ ] До/после: `Get-FileHash "$env:LOCALAPPDATA\w-clock\schedules.json"
      -Algorithm SHA256` даёт один и тот же хеш; резервные копии не тронуты.

**Не проверено автоматически (нужна ручная проверка):**

1. Живой вход: реальный системный браузер, consent screen Google, ввод
   аккаунта/2FA, возврат на loopback, реальные PKCE и `sub` из UserInfo,
   поведение при отказе, тайм-аут и отмена в браузере.
2. Живой Calendar API: настоящие HTTPS-сертификаты/прокси, пагинация и данные
   реальных календарей, повторяющиеся события/исключения, реальные квоты
   403/429/503, истечение и ротация refresh token, отзыв на стороне Google.
3. Нативный интерфейс Windows: контекстное меню, диалог менеджера, вкладки
   Яндекс/Google, кнопка «Выбрать JSON клиента…» и её модальный системный
   диалог (включая отмену и закрытие окна во время него), поле пароля (его быть
   не должно), реальное всплывающее окно tooltip, DPI/масштаб, положение окна,
   пробуждение из сна, иконка в трее. Автотесты проверяют только модель, layout
   и кадр Paper, а не окно Win32.
4. Реальный профиль пользователя и его DPAPI: тесты используют временный
   конверт текущего пользователя. Не запускайте автотесты против личного
   `%LOCALAPPDATA%\w-clock\calendar-vault.bin`.

Автотесты дополнительно подтверждают: `cargo test --locked` — зелёный, включая
регрессию Яндекс-календаря и общего Paper. Запуск приложения и реальные
профили в этой приёмке не использовались.
