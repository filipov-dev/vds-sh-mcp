# Установка и обновление

`vds-sh-mcp` — один бинарник: и сервер MCP (`serve`), и команды для учётных данных (`auth`), регистрации в клиентах (`connect`) и настроек профилей (`ui`). Готовые сборки есть для macOS, Linux и Windows; на других платформах соберите бинарник из исходников.

## Платформы

| Платформа | Сборка | Хранилище учётных данных |
| --- | --- | --- |
| macOS, Apple silicon и Intel | универсальный бинарник, подписан и нотаризован | Keychain |
| Linux x86_64 | статический бинарник (musl), без зависимостей | Secret Service |
| Linux aarch64 | статический бинарник (musl), без зависимостей | Secret Service |
| Windows x86_64 | [архив `.zip`](#windows), без зависимостей, не подписан | Credential Manager |

Linux-бинарник собран статически: ему не нужны glibc определённой версии, `libdbus-1` и другие системные библиотеки, он запускается в любом дистрибутиве, включая Alpine и slim-образы. Для HTTPS-запросов к кабинету нужны корневые сертификаты системы (пакет `ca-certificates`; в обычных дистрибутивах он уже есть).

В Linux учётные данные хранятся через Secret Service (GNOME Keyring, KDE Wallet, KeePassXC и т. п.): демон должен быть запущен в сессии D-Bus пользователя. На безголовой машине сначала поднимите сессию с разблокированным хранилищем, например `dbus-run-session -- sh`, а внутри него `gnome-keyring-daemon --unlock --components=secrets` (пароль хранилища читается из stdin).

## Установочный скрипт

Одна команда для Linux (x86_64, aarch64) и macOS, Homebrew не нужен:

```bash
curl -fsSL https://codeload.github.com/filipov-dev/vds-sh-mcp/tar.gz/refs/heads/install | tar -xzO | sh
```

Адрес — архив ветки `install` копии репозитория на GitHub: в ней лежит только `install.sh` со списком релизов (адреса архивов и их SHA-256); список туда записывает релизный конвейер. `tar -xzO` печатает скрипт, `sh` выполняет. Архивы релизов тоже лежат на GitHub.

Что делает скрипт:

- определяет ОС и архитектуру и выбирает архив релиза (`linux-x86_64`, `linux-aarch64` или `macos-universal`; для macOS один универсальный бинарник и для Apple silicon, и для Intel);
- скачивает архив и `SHA256SUMS` релиза (через `curl` или `wget`, только HTTPS) и сверяет сумму архива с `SHA256SUMS` и со списком в скрипте; при расхождении ничего не устанавливает;
- проверяет, что скачанный бинарник запускается на этой системе, и кладёт его в `~/.local/bin/vds-sh-mcp` без `sudo`; замена атомарная — уже запущенный сервер продолжает работать со старой копией;
- если каталога нет в `PATH`, подсказывает, как его добавить.

Повторный запуск обновляет бинарник до последней версии; если она уже стоит, ничего не скачивает (переустановить можно с `--force`). Путь не меняется, поэтому конфигурацию клиентов править не нужно.

Параметры передаются через `sh -s --`:

```bash
# Конкретная версия
curl -fsSL https://codeload.github.com/filipov-dev/vds-sh-mcp/tar.gz/refs/heads/install | tar -xzO | sh -s -- --version v0.1.0

# Другой каталог: бинарник попадёт в /opt/vds-sh/bin
curl -fsSL https://codeload.github.com/filipov-dev/vds-sh-mcp/tar.gz/refs/heads/install | tar -xzO | sh -s -- --prefix /opt/vds-sh
```

| Параметр | Что делает |
| --- | --- |
| `--version vX.Y.Z` | Версия вместо последней (с `v` или без). Список версий — `--list`. |
| `--prefix DIR` | Установить в `DIR/bin` (по умолчанию `~/.local`). |
| `--bin-dir DIR` | Установить ровно в `DIR` (важнее `--prefix`). |
| `--force` | Переустановить, даже если эта версия уже стоит. |
| `--list` | Показать доступные версии и выйти. |
| `-h`, `--help` | Справка. |

Нужны `sh`, `tar`, `curl` или `wget`, `sha256sum` или `shasum`. Чтобы прочитать скрипт перед запуском, сохраните его в файл: `curl -fsSL https://codeload.github.com/filipov-dev/vds-sh-mcp/tar.gz/refs/heads/install | tar -xzO > install.sh`.

## Homebrew

```bash
brew install filipov-dev/tap/vds-sh-mcp
vds-sh-mcp --version
```

Формула ставит готовый бинарник (macOS и Linux). Обновление и удаление:

```bash
brew update && brew upgrade filipov-dev/tap/vds-sh-mcp
brew uninstall filipov-dev/tap/vds-sh-mcp
```

## Готовый архив

Архивы и файл `SHA256SUMS` публикуются на [странице релизов](https://github.com/filipov-dev/vds-sh-mcp/releases). Имя архива: `vds-sh-mcp-<тег>-<платформа>.tar.gz`, например `vds-sh-mcp-v0.1.0-linux-x86_64.tar.gz` (для Windows — `.zip`, см. [ниже](#windows)). Внутри — каталог с бинарником `vds-sh-mcp`, `README.md` и лицензиями.

Проверьте контрольную сумму (из каталога, куда скачаны архив и `SHA256SUMS`):

```bash
# Linux
grep linux-x86_64 SHA256SUMS | sha256sum -c -

# macOS
grep macos-universal SHA256SUMS | shasum -a 256 -c -
```

Распакуйте и установите бинарник в каталог из `PATH`:

```bash
tar -xzf vds-sh-mcp-v0.1.0-linux-x86_64.tar.gz
sudo install -m 0755 vds-sh-mcp-v0.1.0-linux-x86_64/vds-sh-mcp /usr/local/bin/
vds-sh-mcp --version
```

Чтобы обновиться, замените бинарник новым по тому же пути: конфигурацию клиентов трогать не нужно.

## Windows

Для Windows есть только архив `vds-sh-mcp-<тег>-windows-x86_64.zip` на [странице релизов](https://github.com/filipov-dev/vds-sh-mcp/releases): установочный скрипт и Homebrew Windows не поддерживают. Внутри архива — каталог с `vds-sh-mcp.exe`, `README.md` и лицензиями. Бинарнику не нужен Visual C++ Redistributable и другие библиотеки. Учётные данные хранятся в Windows Credential Manager, настройки профилей — в `%APPDATA%\vds-sh-mcp\profiles.toml`.

Скачайте архив и `SHA256SUMS` в один каталог и выполните в PowerShell из него (тег замените на тег нужного релиза):

```powershell
$tag = 'vX.Y.Z'
$zip = "vds-sh-mcp-$tag-windows-x86_64.zip"

# Контрольная сумма: значение должно совпасть со строкой архива в SHA256SUMS
(Get-FileHash $zip -Algorithm SHA256).Hash.ToLower()
Select-String -SimpleMatch $zip SHA256SUMS

# Распаковка и установка в профиль пользователя (права администратора не нужны)
Unblock-File $zip
Expand-Archive $zip -DestinationPath "$env:TEMP\vds-sh-mcp" -Force
$dir = "$env:LOCALAPPDATA\Programs\vds-sh-mcp"
New-Item -ItemType Directory -Force $dir | Out-Null
Copy-Item "$env:TEMP\vds-sh-mcp\vds-sh-mcp-$tag-windows-x86_64\vds-sh-mcp.exe" $dir -Force
```

Добавьте каталог в `PATH` пользователя (один раз) и откройте новое окно терминала:

```powershell
$dir = "$env:LOCALAPPDATA\Programs\vds-sh-mcp"
$path = [Environment]::GetEnvironmentVariable('Path', 'User')
if (($path -split ';') -notcontains $dir) {
  [Environment]::SetEnvironmentVariable('Path', "$path;$dir", 'User')
}
```

```powershell
vds-sh-mcp --version
```

Бинарник не подписан сертификатом подписи кода. Если открыть его из Проводника или браузера, SmartScreen может показать «Система Windows защитила ваш компьютер»: проверьте контрольную сумму и нажмите «Подробнее» → «Выполнить в любом случае». `Unblock-File` снимает с архива отметку «загружено из интернета», и распакованный бинарник её не получает.

Чтобы обновиться, замените `vds-sh-mcp.exe` новым по тому же пути: конфигурацию клиентов трогать не нужно. Пока клиент держит сервер запущенным, файл занят — закройте клиент или сначала переименуйте старый файл (`Rename-Item vds-sh-mcp.exe vds-sh-mcp.old.exe`; переименовать запущенный файл Windows разрешает) и удалите его после перезапуска клиента.

## Из исходников

Нужен Rust 1.88 или новее (`rustup` подхватит канал из `rust-toolchain.toml`) и компилятор C для криптографии TLS. Системные библиотеки D-Bus и OpenSSL не нужны. Для сборки в Windows нужны Visual Studio Build Tools с компилятором MSVC ([Разработка](development.md#windows)).

```bash
cargo build --release
```

Бинарник: `target/release/vds-sh-mcp` (в Windows — `target\release\vds-sh-mcp.exe`). Скопируйте его в каталог из `PATH` или установите сразу:

```bash
cargo install --path crates/vds-sh-mcp
```

## Первый запуск

1. Зарегистрируйте сервер в клиенте MCP:

```sh
vds-sh-mcp connect claude-code      # Claude Code, по умолчанию для всех проектов пользователя
vds-sh-mcp connect codex            # Codex ($CODEX_HOME/config.toml)
```

Если у профиля ещё нет учётных данных, `connect` спрашивает логин и пароль кабинета в терминале (пароль — скрытым вводом), проверяет вход и сохраняет их только в системном хранилище: кабинет не принял — ничего не сохраняется. Новый профиль создаётся только на чтение. В конфигурацию клиента попадает только команда `vds-sh-mcp serve --profile <профиль>`, без флагов доступа и без секретов. Существующая запись этого сервера обновляется; запись другого сервера с тем же именем не заменяется. `--scope project` регистрирует сервер в `.mcp.json` текущего каталога (только Claude Code).

Учётные данные можно ввести и отдельно, без регистрации: `vds-sh-mcp auth login [--profile <имя>]`. `vds-sh-mcp auth status` показывает, сохранены ли они (сами значения не печатаются), настройки профиля и его регистрации в клиентах.

2. Поднимите уровень доступа, если агенту нужны операции с серверами (по умолчанию — только чтение):

```sh
vds-sh-mcp ui
```

Утилите нужен интерактивный терминал: запускайте её в окне терминала, а не из скрипта или агента. В ней меняются уровень доступа, наборы инструментов, каталоги для файлов (`allow_path`), таймаут, предел размера ответа и уровень логов; там же видны регистрации в клиентах, проверка входа и список инструментов профиля. На macOS повышение уровня требует Touch ID или пароля владельца. Подробно об уровнях — [в безопасности](security.md#уровни-доступа-и-одобрение).

Другие клиенты MCP настраиваются вручную:

```json
{
  "mcpServers": {
    "vds-sh": {
      "command": "vds-sh-mcp",
      "args": ["serve", "--profile", "default"]
    }
  }
}
```

Имя сервера в клиенте: `vds-sh` для профиля `default`, `vds-sh-<профиль>` для остальных. Для отдельного агента заведите свой профиль (`connect --profile <имя>` или `auth login --profile <имя>`) — у каждого профиля свои учётные данные и свой уровень доступа.

Проверить профиль из консоли можно так же, как его видит агент: `vds-sh-mcp call` печатает доступные инструменты, `vds-sh-mcp call list_servers` вызывает инструмент.

Файл профилей: `~/.config/vds-sh-mcp/profiles.toml` в Linux (учитывается `XDG_CONFIG_HOME`), `~/Library/Application Support/vds-sh-mcp/profiles.toml` в macOS, `%APPDATA%\vds-sh-mcp\profiles.toml` в Windows. В нём нет секретов: только клиент, уровень доступа, наборы инструментов и пределы. Профиль создают `auth login` и `connect`, настройки меняет `vds-sh-mcp ui`, а `serve` и `call` файл только читают.

## Обновление с версии 0.2

Профили, учётные данные и одобрения прежних версий читаются без изменений. Изменились имена инструментов и команды CLI: смотрите [переход на 0.3](migration.md).

## Удаление

1. Отключите сервер в конфигурации клиентов (запись `vds-sh` или `vds-sh-<профиль>` в `mcpServers`; в Claude Code — `claude mcp remove vds-sh`).
2. Удалите учётные данные, одобрение прав и профиль: `vds-sh-mcp auth logout --profile <имя> --forget` для каждого профиля.
3. Удалите бинарник (`brew uninstall filipov-dev/tap/vds-sh-mcp`, скрипт ставит его в `~/.local/bin`, из исходников — путь из `PATH`) и, если он больше не нужен, файл `profiles.toml`.
