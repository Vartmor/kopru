# Köprü

Discord'u, DPI engelini aşan yerel bir köprü (proxy) üzerinden açan küçük bir
masaüstü uygulaması. Windows ve Linux'ta çalışır, **yönetici izni istemez**.

## Nasıl çalışır?

- Bilgisayarında yalnızca `127.0.0.1` üzerinde dinleyen bir proxy açar.
- Discord'u bu proxy'yi kullanacak şekilde başlatır (`--proxy-server`).
- Alan adlarını operatörün DNS'i yerine **DNS-over-HTTPS** ile çözer
  (Cloudflare ve Google). DoH çalışmazsa Yandex DNS, UDP 1253 üzerinden
  şifresiz yedek olarak kullanılır.
- HTTPS bağlantısının ilk paketini (TLS ClientHello) alan adının ortasından
  iki TLS kaydına böler. Sunucu bunu sorunsuz birleştirir; kayıtları
  birleştirmeyen DPI ise hangi siteye gidildiğini göremez.
- Sesli sohbet (UDP) köprüden geçmez, doğrudan gider.

Başka hiçbir uygulamanın trafiğine dokunmaz; sistem ayarlarını değiştirmez.

## Kurulum

Bilgisayarında Discord yoksa sorun değil: Köprü'yü açınca **Discord'u indir ve
kur** düğmesi çıkar. Köprü, Discord'un resmi kurulum dosyasını engele takılmadan
kendi köprüsü üzerinden indirir, kurar ve köprüyle açar (Windows'ta yaklaşık
160 MB; Linux'ta 5 MB, asıl uygulama ilk açılışta iner).

### Windows

1. `Kopru.exe` dosyasını istediğin bir klasöre koy ve çalıştır.
2. "Windows bilgisayarınızı korudu" uyarısı çıkarsa:
   **Ek bilgi → Yine de çalıştır** (uygulama imzalı değil).
3. Discord kurulu değilse panelden **Discord'u indir ve kur**'a bas.

Windows 10/11'de hazır gelen WebView2 kullanılır; çok eski bir Windows 10'da
pencere açılmazsa Microsoft'un "WebView2 Runtime" paketini kur.

### Linux

- **Debian / Ubuntu / Mint:** `sudo apt install ./Kopru_0.4.0_amd64.deb`
- **Diğer dağıtımlar:** `Kopru_0.4.0_amd64.AppImage` dosyasını çalıştırılabilir
  yap (`chmod +x`) ve aç.

Discord'un paket, Flatpak, Snap ya da tar.gz sürümü desteklenir. Discord'u
Köprü kurarsa `~/.local/share/kopru` altına (root gerekmeden) kurulur ve
uygulama menüsüne Köprü üzerinden açılan bir **Discord** kısayolu eklenir.

## Kullanım

Köprü’yü açınca, otomatik başlatma açıksa önce bağlantı sınanır. Test geçerse Discord başlatılır. Pencereyi kapatınca
Köprü tepside (saatin yanında) çalışmaya devam eder. **Discord'un bağlı
kalması için Köprü açık olmalı.**

| Ayar | Ne yapar |
|---|---|
| Köprü açılınca Discord'u başlat | Köprü açıldığında Discord kapalıysa açar. |
| Bilgisayar açılınca Köprü'yü başlat | Oturum açınca Köprü tepside başlar (Discord'u da açar). |
| Köprüsüz açılan Discord'u otomatik düzelt | Discord kendi kısayolundan açılırsa birkaç saniye içinde köprüyle yeniden başlatır. |
| Köprüden çıkınca Discord'u da kapat | Köprü olmadan Discord bağlanamayacağı için ikisini birlikte kapatır. |

**Bağlantı testi** düğmesi DNS'in ve Discord sunucularına erişimin çalışıp
çalışmadığını gösterir. Windows’ta güncelleme manifesti ve paket sunucusu da sınanır. Sorun olduğunda veya UDP yedeği kullanıldığında
sağlayıcıların sonuçlarını da gösterir. Sertifika hatalarında, okunabiliyorsa
sertifikayı verenin adı görünür. **Kayıtlar** bölümünden bu satırları
paylaşabilirsin.

## Bilinen sınırlar

- Yalnızca Discord masaüstü uygulaması içindir; tarayıcıdaki Discord'u
  etkilemez.
- Operatörün engelleme yöntemi değişirse bölme yöntemi işe yaramayabilir.

## Derleme (geliştiriciler için)

```bash
npm install
npx tauri build                  # Linux: .deb + AppImage
./scripts/build-windows.sh       # Linux'tan Windows .exe (cargo-xwin)
cargo test -p kopru-core         # çekirdek testleri
cargo run -p kopru-core --bin kopru-proxy -- --test   # arayüzsüz köprü testi
```

Linux'ta derlemek için: `libwebkit2gtk-4.1-dev`, `libayatana-appindicator3-dev`,
`librsvg2-dev`. Windows çapraz derleme için: `rustup target add
x86_64-pc-windows-msvc`, `cargo install cargo-xwin`, `clang` ve `llvm`
paketleri (cargo-xwin, Microsoft'un MSVC CRT ve Windows SDK dosyalarını
indirir; bunlar Microsoft'un lisansına tabidir).
