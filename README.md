# app_image_icons

Один бинарник, который делает AppImage'ы из `~/Applications` полноценными
приложениями в меню — и не делает больше ничего.

Следит **только** за `~/Applications`, через inotify, без опроса по таймеру.

## Зачем

`appimaged` из go-appimage умеет то же самое, но: сканирует `/opt`,
`~/Загрузки` и `*/Applications` на всех точках монтирования, держит AppImage
смонтированными в `/tmp/.mount_*`, складывает иконки в `~/.cache/thumbnails`
(оттуда их выметает любая чистка кэша), прописывает custom action в Thunar и
ставит `Exec=` через самого себя. Здесь — один каталог, две папки с записями и
ничего лишнего.

## Установка

```bash
cargo build --release --target x86_64-unknown-linux-musl   # статика, ~475 КБ
install -m755 target/x86_64-unknown-linux-musl/release/app_image_icons ~/.local/bin/
app_image_icons install
```

Обычная сборка (`cargo build --release`, glibc) тоже работает, но тогда RSS
около 2.4 МБ вместо 0.5 — остальное съедает подгрузка libc.

## Режимы

```
app_image_icons install   # поставить systemd --user сервис и запустить
app_image_icons remove    # остановить, снять сервис, удалить свои записи и иконки
app_image_icons daemon    # режим демона (так его запускает systemd)
app_image_icons           # справка
```

## Как это работает

**Подписка на изменения.** `inotify_add_watch` на `~/Applications`, маска
`IN_CLOSE_WRITE | IN_MOVED_TO | IN_MOVED_FROM | IN_DELETE`. `IN_CLOSE_WRITE`
ловит конец копирования (`cp`, загрузка из браузера), `IN_MOVED_TO` — переезд
файла из другого каталога. Никаких таймеров и периодических сканов.

**Что считается AppImage.** Проверяется сигнатура: байты `AI` и тип `0x01`/`0x02`
на смещении 8. Файл без неё игнорируется, даже если он лежит в каталоге.
Если у файла нет бита исполнения — он ставится.

**Метаданные.** Из образа достаются `*.desktop` (а если в корне его нет — из
`usr/share/applications/*.desktop`) и `.DirIcon`. Верхний `.desktop` в AppImage
часто является симлинком внутрь AppDir, поэтому цель симлинка распаковывается
отдельно. Берутся `Name`, `Comment`, `Categories`, `StartupWMClass`, `Terminal`.

**Запись.** `~/.local/share/applications/<slug>.desktop`:

* `Exec=` и `TryExec=` — абсолютный путь к самому AppImage;
* `Icon=<slug>`;
* `X-AppImage-Path=` — по нему запись находится при удалении;
* `X-AppImage-Icons-Managed=true` — метка «моя», чтобы не тронуть чужие записи.

**Иконка.** PNG кладётся в `hicolor/256x256/apps/<slug>.png`, SVG — в
`hicolor/scalable/apps/<slug>.svg`. Если такого каталога нет в `Directories=`
у `index.theme`, он дописывается. В кэш тамбнейлов не лезем.

**Удаление.** Пришёл `IN_DELETE`/`IN_MOVED_FROM` — среди своих записей
находится та, у которой `X-AppImage-Path` совпадает, и сносится вместе с
иконкой. При старте демон делает то же самое для всех записей сразу: если
файлы удалили, пока он не работал, они уберутся.

**Если каталог исчез.** inotify присылает `IN_IGNORED`, демон выходит, systemd
(`Restart=always`) поднимает его заново — тот пересоздаёт `~/Applications` и
подписывается снова.

## Ресурсы

| | |
|---|---|
| RSS | **488 КБ** (PSS столько же, статическая musl-сборка) |
| потоков | 1 |
| зависимостей | 0 (`libc` через `std`, inotify — через `extern "C"`) |
| бинарник | 475 КБ, static-pie, stripped |

## Ограничения

* Только AppImage type 1/2. Артефакты вида `.deb`, Flatpak и обычные ELF не
  поддерживаются осознанно.
* Интеграция распаковывает из образа два-три файла. На 300-МБ AppImage это
  занимает около секунды при первом появлении файла; дальше ничего не
  происходит.
* MIME-хендлеры (`application/vnd.appimage`, `x-scheme-handler/*`) не
  регистрируются — только меню и иконки.
* Чужие `.desktop` не трогаются. Если у вас уже есть ручная запись для того же
  AppImage, в меню будет две.
* SVG-иконка останется SVG: конвертера в PNG внутри нет.

## Удаление

```bash
app_image_icons remove
```

Снимает сервис, удаляет `~/.config/systemd/user/app-image-icons.service` и все
`.desktop`/иконки со своей меткой. Ваши собственные записи остаются на месте.
