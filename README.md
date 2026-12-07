# discord-tui

Терминальный клиент Discord на Rust: подключение к настоящему Discord через
Gateway (WebSocket) и REST API, интерфейс на `ratatui`.

```
┌ Servers ──────┬ # my-server ────────┬ #general · my-server ──────────────┐
│ # Rust RU     │ # general           │ 12:04  Alice  привет!              │
│ # Друзья      │ # random            │ 12:05  Bob    как дела?            │
│ @ Direct Msgs │ # off-topic         │                                    │
└───────────────┴─────────────────────┴────────────────────────────────────┘
```

## ⚠️ Важно: ToS

Discord **запрещает** автоматизацию пользовательских аккаунтов и сторонние
клиенты, работающие от имени пользователя (self-bot). Использование токена
своего аккаунта здесь может привести к блокировке. Для экспериментов
используйте **токен бота** (`--bot`), созданного в
[Developer Portal](https://discord.com/developers/applications).

Для бота включите в Portal → Bot → **Privileged Gateway Intents**:
`MESSAGE CONTENT INTENT` (иначе текст сообщений будет пустым).

## Сборка и запуск

```powershell
cargo build --release
```

Токен можно передать четырьмя способами (проверяются по порядку):

```powershell
# 1. аргументом
.\target\release\discord-tui.exe --token "ВАШ_ТОКЕН" --bot

# 2. через переменную окружения
$env:DISCORD_TOKEN = "ВАШ_ТОКЕН"
.\target\release\discord-tui.exe --bot

# 3. сохранить в системный keyring (Windows Credential Manager) и забыть про токен
.\target\release\discord-tui.exe --token "ВАШ_ТОКЕН" --bot --save-token
.\target\release\discord-tui.exe --bot
# удалить из keyring:
.\target\release\discord-tui.exe --forget-token

# 4. через config.toml (рядом с exe или в %APPDATA%\discord-tui\config.toml)
Copy-Item config.example.toml config.toml
```

Если токен начинается с `Bot `, флаг `--bot` подставляется автоматически.

## Управление

| Клавиша | Действие |
|---|---|
| `Tab` / `Shift-Tab` | переключение панелей (серверы → каналы → ввод) |
| `↑` `↓` / `j` `k` | выбор сервера/канала |
| `Enter` | открыть канал / начать ввод |
| `i` | начать ввод |
| `Esc` | выйти из режима ввода |
| `PgUp` `PgDn` | прокрутка чата |
| `Home` `End` | в начало / в конец |
| `r` | перезагрузить каналы и историю |
| `?` | справка |
| `q` / `Ctrl-C` | выход |

## Что реализовано

- Gateway v10: HELLO, IDENTIFY, RESUME, heartbeat, переподключение;
- кэш сессии (`%APPDATA%\discord-tui\session.json`): быстрый RESUME после рестарта;
- экспоненциальный backoff с джиттером (1 → 30 с) и сброс после успешного READY;
- события `READY`, `GUILD_CREATE`, `MESSAGE_CREATE` в реальном времени;
- живые правки и удаления сообщений (`MESSAGE_UPDATE` / `MESSAGE_DELETE`);
- вложения, embed'ы, ответы на сообщения и реакции с подсчётом (свои — акцентом);
- индикатор «X печатает…» (`TYPING_START`, гаснет через 8 секунд);
- пагинация истории: `PgUp` на верху списка подгружает предыдущие 50 сообщений;
- REST: список серверов, каналы, история сообщений, отправка сообщений;
- обработка rate limit (429, `retry_after`) и временных 5xx с повторами;
- токен в системном keyring Windows (`--save-token` / `--forget-token`);
- запоминание последнего сервера и канала (`%APPDATA%\discord-tui\state.json`);
- интерфейс: серверы, текстовые каналы, чат с переносом строк и скроллом,
  личные сообщения, строка статуса и ошибки;
- лог в `%TEMP%\discord-tui.log`.

## Ограничения (v0.1)

- только текстовые каналы и DM, без голоса;
- реакции и embed'ы отображаются, но поставить реакцию или открыть вложение из TUI нельзя;
- нет индикатора непрочитанных и уведомлений; правка/удаление своих сообщений — только через Discord;
- gateway без zlib-сжатия (`compress=zlib-stream`);
- бот не видит DM, пока ему не напишут (Discord не отдаёт список DM ботам).
