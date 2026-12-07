# YoungDiscord

Нативный клиент Discord на Rust с GUI на `egui`/`eframe`: один бинарник, GPU-рендер,
без Electron и WebView. Подключается к настоящему Discord через Gateway (WebSocket)
и REST API.

```
┌ YoungDiscord ─────────────────────────────────────────────────────────────┐
│ SERVERS          │ # general · My Server                                  │
│ # My Server      │ 12:04  Alice  привет!                                  │
│ # Rust RU        │ 12:05  Bob    как дела?                                │
│ @ Direct Messages│                                                        │
│                  │ ┌────────────────────────────────────────────────────┐ │
│ CHANNELS         │ │ Написать сообщение…                     [Отправить] │ │
│ # general        │ └────────────────────────────────────────────────────┘ │
└───────────────────────────────────────────────────────────────────────────┘
```

## ⚠️ Важно: ToS

Discord **запрещает** сторонние клиенты и автоматизацию пользовательских аккаунтов
(self-bot). Использование токена своего аккаунта может привести к блокировке.
Для экспериментов используйте **токен бота** из
[Developer Portal](https://discord.com/developers/applications).

Для бота включите Portal → Bot → **Privileged Gateway Intents** →
`MESSAGE CONTENT INTENT` (иначе текст сообщений будет пустым).

## Сборка и запуск

```powershell
cargo build --release
.\target\release\youngdiscord.exe
```

Без токена приложение открывает **экран входа**: вставьте токен, при необходимости
отметьте «Это токен бота» — токен сохранится в Windows Credential Manager.

Токен также можно передать заранее:

```powershell
# аргументом
.\target\release\youngdiscord.exe --token "ВАШ_ТОКЕН" --bot

# переменной окружения
$env:DISCORD_TOKEN = "ВАШ_ТОКЕН"
.\target\release\youngdiscord.exe --bot

# сохранить в keyring и больше не указывать
.\target\release\youngdiscord.exe --token "ВАШ_ТОКЕН" --bot --save-token
.\target\release\youngdiscord.exe --forget-token   # удалить из keyring

# через config.toml (рядом с exe или в %APPDATA%\youngdiscord\config.toml)
Copy-Item config.example.toml config.toml
```

Если токен начинается с `Bot `, флаг `--bot` подставляется автоматически.
В release-сборке консольное окно скрыто; лог пишется в `%TEMP%\youngdiscord.log`.

## Управление

| Действие | Как |
|---|---|
| Выбрать сервер | клик по списку слева |
| Выбрать канал | клик по каналу |
| Отправить сообщение | ввести текст и нажать `Enter` (или кнопку) |
| Старые сообщения | прокрутить чат вверх — предыдущая страница догрузится сама |
| Закрыть | стандартная кнопка окна |

## Что реализовано

- GUI на egui 0.38: тёмная тема, панели серверов/каналов, чат, композер, статус-бар;
- экран входа с токеном и сохранением в системный keyring;
- Gateway v10: HELLO, IDENTIFY, RESUME, heartbeat, переподключение с backoff;
- кэш сессии (`%APPDATA%\youngdiscord\session.json`) для быстрого RESUME;
- события `READY`, `GUILD_CREATE`, `MESSAGE_CREATE` в реальном времени;
- живые правки и удаления сообщений (`MESSAGE_UPDATE` / `MESSAGE_DELETE`);
- вложения, embed'ы, ответы и реакции с подсчётом (свои — акцентом);
- индикатор «X печатает…» (`TYPING_START`, гаснет через 8 с);
- пагинация истории по 50 сообщений при прокрутке вверх;
- запоминание последнего сервера и канала (`state.json`);
- REST с обработкой 429 (`retry_after`) и временных 5xx.

## Ограничения (v0.2)

- только текстовые каналы и DM, без голоса;
- реакции и embed'ы отображаются, но поставить реакцию или открыть вложение из клиента нельзя;
- нет непрочитанных, упоминаний и уведомлений;
- gateway без zlib-сжатия (`compress=zlib-stream`);
- бот не видит DM, пока ему не напишут.
