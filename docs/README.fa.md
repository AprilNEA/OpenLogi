> [!WARNING]
> **OpenLogi در حال توسعه فعال است** و هنوز به پایداری نهایی نرسیده است؛ قابلیت‌ها و تنظیمات ممکن است تغییر کنند. برای اطلاع از انتشار نسخه‌های جدید، به مخزن **Star** ⭐ بدهید و گزینه **Watch** 👀 را فعال کنید.

<p align="center">
    <img src="https://assets.openlogi.org/brand/openlogi-icon.png" width="138" alt="OpenLogi"/>
</p>

<h1 align="center">OpenLogi</h1>
<p align="center" dir="rtl"><strong>⚡️ جایگزینی بومی برای Logitech Options+ با رویکرد اجرای محلی، نوشته‌شده با Rust 🦀<br/>از تمام ظرفیت ماوس‌ها، صفحه‌کلیدها و وب‌کم‌های لاجیتک با پروتکل‌های HID++ و UVC استفاده کنید</strong></p>

<div align="center">
    <a href="https://github.com/AprilNEA/OpenLogi/releases/latest" target="_blank">
    <img alt="GitHub release" src="https://img.shields.io/github/v/release/AprilNEA/OpenLogi?style=flat"></a>
    <a href="https://github.com/AprilNEA/OpenLogi/releases" target="_blank">
    <img alt="GitHub downloads" src="https://img.shields.io/github/downloads/AprilNEA/OpenLogi/total.svg?style=flat"></a>
    <a href="https://github.com/AprilNEA/OpenLogi/commits" target="_blank">
    <img alt="GitHub commit" src="https://img.shields.io/github/commit-activity/m/AprilNEA/OpenLogi?style=flat"></a>
    <a href="#مجوز">
    <img alt="License" src="https://img.shields.io/badge/license-MIT%2FApache--2.0-blue?style=flat"></a>
    <img alt="Hits" src="https://hits.aprilnea.com/hits?url=https://github.com/aprilnea/openlogi">
</div>

<div align="center">
    <a href="https://x.com/AprilNEA" target="_blank">
    <img alt="X" src="https://img.shields.io/badge/follow-AprilNEA-black?style=flat&logo=x"></a>
    <a href="https://t.me/+VDtkR5OSAT04NzVh" target="_blank">
    <img alt="telegram" src="https://img.shields.io/badge/chat-telegram-blueviolet?style=flat&logo=Telegram"></a>
</div>

<div align="center">
    <a href="../README.md">
    <img alt="English" src="https://img.shields.io/badge/English-lightgrey?style=flat"></a>
    <a href="README.zh-CN.md">
    <img alt="简体中文" src="https://img.shields.io/badge/%E7%AE%80%E4%BD%93%E4%B8%AD%E6%96%87-lightgrey?style=flat"></a>
    <a href="README.ja.md">
    <img alt="日本語" src="https://img.shields.io/badge/%E6%97%A5%E6%9C%AC%E8%AA%9E-lightgrey?style=flat"></a>
    <a href="README.de.md">
    <img alt="Deutsch" src="https://img.shields.io/badge/Deutsch-lightgrey?style=flat"></a>
    <a href="README.fr.md">
    <img alt="Français" src="https://img.shields.io/badge/Fran%C3%A7ais-lightgrey?style=flat"></a>
    <a href="README.ko.md">
    <img alt="한국어" src="assets/badge-lang-ko.svg"></a>
    <a href="README.ru.md">
    <img alt="Русский" src="https://img.shields.io/badge/%D0%A0%D1%83%D1%81%D1%81%D0%BA%D0%B8%D0%B9-lightgrey?style=flat"></a>
    <a href="README.es.md">
    <img alt="Español" src="https://img.shields.io/badge/Espa%C3%B1ol-lightgrey?style=flat"></a>
    <a href="README.pt-BR.md">
    <img alt="Português" src="https://img.shields.io/badge/Portugu%C3%AAs-lightgrey?style=flat"></a>
    <a href="README.tr.md">
    <img alt="Türkçe" src="https://img.shields.io/badge/T%C3%BCrk%C3%A7e-lightgrey?style=flat"></a>
    <a href="README.fa.md">
    <img alt="فارسی" src="https://img.shields.io/badge/%D9%81%D8%A7%D8%B1%D8%B3%DB%8C-blue?style=flat"></a>
</div>

<p align="center">
    <a href="https://trendshift.io/repositories/42303" target="_blank">
    <img src="https://trendshift.io/api/badge/repositories/42303" alt="AprilNEA%2FOpenLogi | Trendshift" width="250" height="55"/></a>
    <a href="https://www.producthunt.com/products/openlogi?embed=true&amp;utm_source=badge-featured&amp;utm_medium=badge&amp;utm_campaign=badge-openlogi" target="_blank" rel="noopener noreferrer">
    <picture>
        <source media="(prefers-color-scheme: dark)" srcset="https://api.producthunt.com/widgets/embed-image/v1/top-post-badge.svg?post_id=openlogi&amp;theme=dark&amp;period=daily">
        <source media="(prefers-color-scheme: light)" srcset="https://api.producthunt.com/widgets/embed-image/v1/top-post-badge.svg?post_id=openlogi&amp;theme=light&amp;period=daily">
        <img alt="OpenLogi - A local-first alternative to Logitech Options+ | Product Hunt" width="250" height="54" src="https://api.producthunt.com/widgets/embed-image/v1/top-post-badge.svg?post_id=openlogi&amp;theme=light&amp;period=daily">
    </picture></a>
</p>

> **از Options+ خسته شده‌اید؟ OpenLogi را امتحان کنید.**

قابل اجرا روی macOS، لینوکس و ویندوز.

---

## فراتر از Options+

قابلیت‌هایی که OpenLogi ارائه می‌دهد و در Options+ وجود ندارند:

- **سبک و کم‌حجم.** پیاده‌سازی بومی با Rust و GPUI.
- **اجرا روی لینوکس.** لینوکس یکی از پلتفرم‌های اصلی OpenLogi است.
- **حرکت‌های کنترلی روی دکمه‌های سازگار.** برای کنترل‌های پشتیبانی‌شده عملکرد حرکتی تعیین کنید یا این قابلیت را به‌کلی غیرفعال کنید.
- **تنظیمات متنی ساده.** همه تنظیمات در یک فایل TOML ذخیره می‌شوند که می‌توانید به روش دلخواه میان رایانه‌ها همگام کنید.
- **خودکارسازی با اسکریپت.** در کنار رابط گرافیکی، یک رابط خط فرمان کامل و [API خودکارسازی](USAGE.md#automation-api) مبتنی بر JSON برای DPI،‏ SmartShift، قفل Fn و نرخ گزارش‌دهی، به‌همراه ابزارهای عیب‌یابی سخت‌افزار وجود دارد.

## قابلیت‌ها

<p align="center">
    <img src="https://assets.openlogi.org/screenshots/macos/light/devices-grid.png" width="860" alt="فهرست شش دستگاه لاجیتک در OpenLogi: ماوس‌ها، صفحه‌کلید و چراغ Litra">
</p>

### دستگاه‌ها

- گیرنده‌های Logi Bolt و Unifying، اتصال بلوتوث و سیمی، به‌همراه نمایش میزان باتری و وضعیت شارژ
- بخش **Settings → Receivers** تمام جایگاه‌های جفت‌سازی هر گیرنده متصل را نشان می‌دهد، جایگاه‌های خالی و جفت‌سازی‌های قدیمی را مشخص می‌کند و امکان حذف تک‌به‌تک موارد باقی‌مانده را فراهم می‌سازد
- هشدار کمبود باتری در پایین صفحه، یک بار در هر چرخه تخلیه باتری، بدون نیاز به مجوز اعلان سیستم‌عامل
- نشانگر روی صفحه هنگام فعال یا غیرفعال شدن Caps Lock؛ همچنین Num Lock و Scroll Lock در ویندوز و لینوکس
- در macOS، منوی نوار منو فهرست دستگاه‌ها را همراه با وضعیت باتری یا نور نشان می‌دهد، مجوزهای اعطانشده را مشخص می‌کند و دسترسی به تنظیمات پرکاربرد را بدون باز کردن برنامه فراهم می‌سازد: پیش‌تنظیم DPI، حالت چرخ پیمایش، قفل Fn، نور پس‌زمینه، کلیدهای غیرفعال، بازشنوی صدای خود در هدست، روشن یا خاموش کردن چراغ، روشنایی و دمای رنگ. با نگه داشتن ⌥ می‌توانید نوع اتصال هر دستگاه را ببینید

<table>
    <tr>
        <td width="50%"><img src="https://assets.openlogi.org/screenshots/macos/light/cards/easy-switch.png" width="400" alt="کارت Easy-Switch با سه رایانه جفت‌شده"></td>
        <td width="50%" dir="rtl" align="right"><b>Easy-Switch</b><ul><li>مشاهده رایانه جفت‌شده با هر کانال، همراه با سیستم‌عامل و نوع اتصال</li><li>تغییر نام کانال در دستگاه‌هایی که از این قابلیت پشتیبانی می‌کنند</li><li>اختصاص یک دکمه یا جایگاه Actions Ring برای انتقال دستگاه به کانالی دیگر</li></ul></td>
    </tr>
</table>

### دکمه‌ها و عملکردها

<table>
    <tr>
        <td width="50%"><img src="https://assets.openlogi.org/screenshots/macos/light/cards/buttons.png" width="400" alt="تنظیم دکمه‌های MX Master 4 با پنل دکمه حرکتی باز"></td>
        <td width="50%" dir="rtl" align="right"><b>تخصیص مجدد عملکرد دکمه‌ها</b><ul><li>فهرست داخلی عملکردها، میان‌برهای سفارشی، درج متن یا گردش‌کارهای چندمرحله‌ای</li><li>عملکردهای جداگانه برای فشردن کوتاه و نگه داشتن دکمه، و ترکیب‌کلیدهای صحبت با نگه داشتن دکمه که با رها کردن آن آزاد می‌شوند</li><li>حرکت‌های کنترلی روی کلیک میانی، عقب/جلو، DPI/ModeShift، دکمه حرکتی و پنل بازخورد لمسی</li></ul></td>
    </tr>
    <tr>
        <td width="50%"><img src="https://assets.openlogi.org/screenshots/macos/light/cards/actions-ring.png" width="400" alt="ویرایشگر Actions Ring با هشت جایگاه پیرامون نشانگر"></td>
        <td width="50%" dir="rtl" align="right"><b>Actions Ring</b><ul><li>هشت عملکرد در حلقه‌ای پیرامون نشانگر، شامل میان‌برهای سفارشی، برنامه‌ها، متن، اسکریپت‌ها و گردش‌کارها</li><li>چیدمان مستقل برای هر برنامه</li></ul></td>
    </tr>
    <tr>
        <td width="50%"><img src="https://assets.openlogi.org/screenshots/macos/light/cards/keys.png" width="400" alt="صفحه‌کلید MX Keys S با سه کلید اختصاص‌یافته به Launchpad، قفل صفحه و تصویر صفحه"></td>
        <td width="50%" dir="rtl" align="right"><b>کلیدهای صفحه‌کلید</b><ul><li>تخصیص عملکرد کلیدهای رسانه، ایموجی، تصویر صفحه و سایر کلیدهای اختصاصی مانند دکمه‌های ماوس، از جمله میان‌برهای سفارشی فهرست Power User</li><li>بازگرداندن یک کلید به عملکرد پیش‌فرض دستگاه یا بازنشانی تمام ردیف</li></ul></td>
    </tr>
</table>

پروفایل‌های اختصاصی هر برنامه با تغییر برنامه فعال به‌طور خودکار عوض می‌شوند. نام مستعار در بخش `[apps]` امکان استفاده از یک پروفایل برای همان برنامه در پلتفرم‌های مختلف را فراهم می‌کند.

### نشانگر و پیمایش

<table>
    <tr>
        <td width="50%"><img src="https://assets.openlogi.org/screenshots/macos/light/cards/dpi.png" width="400" alt="کارت تنظیم نشانگر با لغزنده DPI"></td>
        <td width="50%" dir="rtl" align="right"><b>نشانگر</b><ul><li>پیش‌تنظیم‌های DPI با امکان جابه‌جایی چرخه‌ای یا انتخاب مستقیم</li><li>سرعت نشانگر و نرخ گزارش‌دهی</li><li>حالت دقت (Precision Mode): با یک دکمه به کمترین سرعت ماوس بروید و دوباره به سرعت قبلی بازگردید</li></ul></td>
    </tr>
    <tr>
        <td width="50%"><img src="https://assets.openlogi.org/screenshots/macos/light/cards/smartshift.png" width="400" alt="کارت SmartShift با حالت چرخ، حساسیت و نیروی پیمایش"></td>
        <td width="50%" dir="rtl" align="right"><b>SmartShift</b><ul><li>حالت چرخ پیمایش و حساسیت آن</li><li>نیروی پیمایش در ماوس‌های مجهز به SmartShift Enhanced</li><li>گزینه تثبیت حالت پله‌ای چرخ پیمایش</li></ul></td>
    </tr>
    <tr>
        <td colspan="2" dir="rtl" align="right"><img src="https://assets.openlogi.org/screenshots/macos/light/cards/scrolling.png" width="820" alt="کارت پیمایش با جهت معکوس، وضوح و پیمایش روان"><br><b>پیمایش</b><ul><li>معکوس کردن جهت پیمایش برای هر دستگاه، به‌صورت بومی یا نرم‌افزاری</li><li>وضوح چرخ پیمایش و پیمایش روان</li><li>در ماوس‌های بدون چرخ جانبی، با نگه داشتن دکمه عقب یا جلو و چرخاندن چرخ اصلی، افقی پیمایش کنید</li><li>تخصیص عملکرد دلخواه به هر جهت چرخ جانبی، به‌تفکیک برنامه</li></ul></td>
    </tr>
</table>

### صفحه‌کلید و نورپردازی

<table>
    <tr>
        <td width="50%"><img src="https://assets.openlogi.org/screenshots/macos/light/cards/keys-backlight.png" width="400" alt="کارت‌های کلیدها و نور پس‌زمینه MX Keys S"></td>
        <td width="50%" dir="rtl" align="right"><b>صفحه‌کلید</b><ul><li>قفل Fn و حفظ چیدمان مطابق سیستم‌عامل میزبان در صفحه‌کلیدهای چندپلتفرمی</li><li>سطح نور پس‌زمینه، روشنایی خودکار، صرفه‌جویی در باتری و مدت روشن ماندن کلیدها</li><li>نمایش سطح نور پس‌زمینه هنگام تغییر آن</li><li>نورپردازی ثابت RGB در صفحه‌کلیدهای سازگار، با رنگ پیش‌فرض یا دلخواه</li></ul></td>
    </tr>
    <tr>
        <td width="50%"><img src="https://assets.openlogi.org/screenshots/macos/light/cards/litra.png" width="400" alt="پنل روشنایی Litra Glow با تنظیم روشنایی و دمای رنگ"></td>
        <td width="50%" dir="rtl" align="right"><b>چراغ‌های Litra</b><ul><li>روشن و خاموش کردن، روشنایی و دمای رنگ</li><li>روشن شدن همراه با دوربین، در صورت تمایل</li><li>حفظ تغییراتی که مستقیماً روی چراغ اعمال می‌شوند</li></ul></td>
    </tr>
</table>

### وب‌کم‌ها

- پشتیبانی آماده‌به‌کار از هر وب‌کم UVC لاجیتک (Brio،‏ StreamCam، سری C920 و...)
- پیش‌نمایش زنده که فقط هنگام مشاهده، دوربین را در اختیار می‌گیرد؛ پس از خروج از پیش‌نمایش، چراغ دوربین خاموش می‌شود
- انتخاب وضوح و نرخ فریم پیش‌نمایش از میان حالت‌هایی که دوربین گزارش می‌کند (این تنظیم فقط پیش‌نمایش OpenLogi را تغییر می‌دهد، نه خروجی سایر برنامه‌ها)
- در macOS و ویندوز، اگر دوربین از طریق اتصال USB کندتر از ظرفیت خود (درگاه، هاب یا کابل USB 2) متصل باشد، هشدار داده می‌شود؛ زیرا در مقایسه با USB 3 وضوح‌ها و نرخ‌های فریم کمتری ارائه می‌کند
- بزرگ‌نمایی، چرخش افقی، شیب عمودی، فوکوس، نوردهی، تراز سفیدی و سایر کنترل‌های UVC مستقیماً روی سخت‌افزار اعمال می‌شوند تا Meet،‏ Zoom و OBS نیز تغییرات را دریافت کنند
- پروفایل‌های داخلی پیش‌فرض، پخش زنده و تماس تصویری، به‌همراه نسخه‌های ذخیره‌شده دلخواه، به‌تفکیک دوربین

پوشش قابلیت‌ها به امکانات گزارش‌شده توسط هر دستگاه بستگی دارد؛ برنامه تنها کنترل‌هایی را نمایش می‌دهد که دستگاه از آن‌ها پشتیبانی می‌کند.

### پشتیبانی از پلتفرم‌ها

| قابلیت | macOS | Windows | Linux |
| --- | --- | --- | --- |
| تخصیص مجدد دکمه‌های ماوس و حرکت‌های کنترلی | ✓ | ✓ | ✓ |
| کلیدهای اختصاصی صفحه‌کلید (رسانه، ایموجی، تصویر صفحه و...) | ✓ | ✓ | ✓ |
| تخصیص مجدد کلیدهای F1 تا F12 | ✓ | ✓ | — |
| پروفایل‌های اختصاصی هر برنامه | ✓ | ✓ | X11, wlroots (sway, Hyprland), GNOME با [افزونه همراه](../crates/openlogi-hook/gnome-shell-extension/README.md), KDE Plasma با [اسکریپت همراه KWin](../crates/openlogi-hook/kwin-script/README.md) |
| پروفایل ماوس بر اساس پنجره زیر نشانگر | ✓ | ✓ | فقط X11 |
| حلقه عملکردها در محل نشانگر | ✓ | ✓ | ✓; در GNOME Wayland به [افزونه همراه](../crates/openlogi-hook/gnome-shell-extension/README.md) نیاز است |
| کلیدهای رسانه | بومی | بومی | D-Bus MPRIS |
| عملکردهای مدیر پنجره (میزکارها، Mission Control و...) | بومی | معادل‌های بومی | GNOME, KDE (KWin), Hyprland; برخی عملکردهای مختص macOS اجرا نمی‌شوند |
| آیکون نوار منو / سینی سیستم | ✓ | ✓ | — |
| کنترل دستگاه از منوی نوار منو / سینی سیستم | ✓ | — | — |
| به‌روزرسانی درون‌برنامه‌ای | Sparkle | داخلی | داخلی |

## نصب

> [!IMPORTANT]
> ابتدا **Logi Options+** (و Solaar در لینوکس) را ببندید. در هر لحظه تنها یک برنامه می‌تواند کنترل گیرنده را در اختیار داشته باشد.
> در macOS، برنامه **Karabiner-Elements** نیز دسترسی انحصاری به صفحه‌کلید بلوتوثی تحت کنترل خود دارد. گزینه **Modify events** را برای آن صفحه‌کلید در Karabiner-Elements → Settings → Devices غیرفعال کنید.

| پلتفرم | سیستم | معماری |
| --- | --- | --- |
| macOS | macOS 13 یا جدیدتر | Apple silicon, Intel |
| Linux | GLIBC 2.35 یا جدیدتر | x86_64, arm64 |
| Windows | آزمایش‌شده روی Windows 11 | x86_64, arm64 |

هر فایل قابل دانلود دارای امضای minisign و یک ورودی در `SHA256SUMS` است. برای ساخت از کد منبع، [DEVELOPMENT.md](DEVELOPMENT.md) را ببینید.

### macOS

<p>
    <a href="https://openlogi.org/download/mac-arm64"><img src="https://assets.openlogi.org/brand/buttons/download-macos-arm64.png" width="260" alt="Download for Mac: Apple silicon (.dmg)"></a>
    &nbsp;
    <a href="https://openlogi.org/download/mac-x64"><img src="https://assets.openlogi.org/brand/buttons/download-macos-x64.png" width="260" alt="Download for Mac: Intel (.dmg)"></a>
</p>

یا با Homebrew:

```sh
brew install --cask openlogi
```

OpenLogi را اجرا کنید و هنگام درخواست macOS، مجوزهای **Accessibility** و **Input Monitoring** را اعطا کنید. پس از آن، برنامه از طریق Sparkle خود را به‌روزرسانی می‌کند.

### Linux

<p>
    <a href="https://openlogi.org/download/linux"><img src="https://assets.openlogi.org/brand/buttons/download-linux-deb.png" width="260" alt="Download for Linux: Debian, Ubuntu (.deb)"></a>
    &nbsp;
    <a href="https://openlogi.org/download/linux-rpm"><img src="https://assets.openlogi.org/brand/buttons/download-linux-rpm.png" width="260" alt="Download for Linux: Fedora, SUSE (.rpm)"></a>
    &nbsp;
    <a href="https://openlogi.org/download/linux-arch"><img src="https://assets.openlogi.org/brand/buttons/download-linux-arch.png" width="260" alt="Download for Linux: Arch (.pkg.tar.zst)"></a>
</p>

یا بسته مناسب توزیع خود را با یک دستور نصب کنید. این دستور امضای minisign را بررسی و عامل اجرایی (agent) را راه‌اندازی می‌کند؛ ابتدا `minisign` را نصب کنید:

```sh
curl -fsSL https://github.com/AprilNEA/OpenLogi/releases/latest/download/install.sh | sh
```

در Arch Linux، بسته AUR به نام [`openlogi`](https://aur.archlinux.org/packages/openlogi) نسخه منتشرشده را از کد منبع می‌سازد:

```sh
yay -S openlogi
```

برای مطالعه اسکریپت پیش از اجرا و راهنمای بسته AUR،‏ Flatpak،‏ NixOS و توزیع‌های فاقد systemd، به [INSTALL-linux.md](INSTALL-linux.md) مراجعه کنید.

### Windows

<p>
    <a href="https://openlogi.org/download/windows"><img src="https://assets.openlogi.org/brand/buttons/download-windows-msi.png" width="260" alt="Download for Windows: installer (.msi)"></a>
    &nbsp;
    <a href="https://openlogi.org/download/windows-zip"><img src="https://assets.openlogi.org/brand/buttons/download-windows-zip.png" width="260" alt="Download for Windows: portable (.zip)"></a>
</p>

یا با WinGet،‏ Scoop یا Chocolatey:

```powershell
winget install AprilNEA.OpenLogi
```

```powershell
scoop bucket add extras
scoop install openlogi
```

```powershell
choco install openlogi
```

## استفاده (CLI)

به [USAGE.md](USAGE.md) مراجعه کنید.

## پیکربندی

تنظیمات با قالب ساده TOML ذخیره می‌شوند و هنگام ذخیره، پیوندهای نمادین فایل‌های پیکربندی حفظ می‌شوند. به [CONFIGURATION.md](CONFIGURATION.md) مراجعه کنید.

## توسعه

به [DEVELOPMENT.md](DEVELOPMENT.md)، از جمله بخش [ایمنی رهگیری ورودی در macOS](DEVELOPMENT.md#macos-input-hook-safety)، مراجعه کنید.

## قدردانی

### مشارکت‌کنندگان

<a href="https://github.com/AprilNEA/OpenLogi/graphs/contributors">
    <img src="https://contrib.rocks/image?repo=AprilNEA/OpenLogi" alt="Contributors">
</a>

لوگو و آیکون برنامه، اثر [@kubai087](https://github.com/kubai087).

### سپاسگزاری

- [Solaar](https://github.com/pwr-Solaar/Solaar) برای مستندسازی آزاد پروتکل HID++ لاجیتک و رفتار دستگاه‌ها.
- [Mouser](https://github.com/TomBadash/Mouser) اثر [@TomBadash](https://github.com/TomBadash) برای الهام‌بخشی به ساخت جایگزینی محلی و بدون نیاز به حساب کاربری برای Options+.

### زیرساخت

<a href="https://namespace.so/github-actions?utm_source=oss&utm_campaign=openlogi" target="_blank" rel="noopener noreferrer">
    <img src="https://namespace.so/oss/badge.svg" alt="CI powered by Namespace" height="32">
</a>

## مجوز

کد این مخزن با دو مجوز عرضه می‌شود و می‌توانید یکی از آن‌ها را انتخاب کنید:

- مجوز Apache نسخه ۲٫۰ ([LICENSE-APACHE](../LICENSE-APACHE))
- مجوز MIT ([LICENSE-MIT](../LICENSE-MIT))


### لوگو و عناصر هویت بصری

لوگو و آیکون برنامه OpenLogi (عناصر هویت بصری در مسیر [`design/`](../design/)) متعلق به AprilNEA با حق نشر © 2026 هستند. تمامی حقوق محفوظ است و مجوزهای MIT و Apache بالا شامل آن‌ها نمی‌شوند؛ به [`design/LICENSE`](../design/LICENSE) مراجعه کنید. فورک کردن کد هیچ حقی برای استفاده از نام، لوگو یا آیکون OpenLogi ایجاد نمی‌کند؛ لطفاً بدون دریافت مجوز کتبی قبلی، از آن‌ها برای معرفی پروژه‌ها، فورک‌ها یا توزیع‌های خود استفاده نکنید.

---

**این پروژه وابسته به Logitech نیست.** نام‌های «Logitech»، «MX Master» و «Options+» علائم تجاری Logitech International S.A. هستند.

## فعالیت مخزن

![Repobeats analytics image](https://repobeats.com/AprilNEA/OpenLogi "Repobeats analytics image")
