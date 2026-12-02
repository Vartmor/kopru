# Köprü

Discord'u, DPI engelini aşan yerel bir köprü (proxy) üzerinden açan küçük bir
Windows 10 ve 11 (x64) masaüstü uygulaması. **Yönetici izni istemez**.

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

1. [Kopru.exe dosyasını indir](https://github.com/Vartmor/kopru/releases/download/v0.5.0/Kopru.exe) ve çalıştır.
2. Windows SmartScreen uyarısı çıkarsa **Ek bilgi → Yine de çalıştır** seçeneğini kullan.
3. Discord kurulu değilse **Discord’u kur** düğmesine bas. Köprü yaklaşık
   160 MB boyutundaki resmî Discord kurulum dosyasını indirir ve çalıştırır.

Köprü, arayüzü göstermek için Windows’un Microsoft Edge WebView2 çalışma
ortamını kullanır.

## Kullanım

Otomatik başlatma açıksa Köprü önce bağlantıyı sınar. Test geçerse Discord
başlatılır. Pencereyi kapatınca Köprü tepside (saatin yanında) çalışmaya devam eder. **Discord'un bağlı
kalması için Köprü açık olmalı.**

| Ayar | Ne yapar |
|---|---|
| Köprü açılınca Discord’u başlat | Discord kapalıysa bağlantıyı sınar ve başarılıysa açar. |
| Bilgisayarla birlikte Köprü’yü aç | Windows oturumu açılınca Köprü tepside başlar. |
| Köprüsüz açılan Discord'u otomatik düzelt | Discord kendi kısayolundan açılırsa birkaç saniye içinde köprüyle yeniden başlatır. |
| Köprüden çıkarken Discord’u kapat | Tepsiden çıkış yapınca Discord da kapanır. |

**Bağlantı → Test et**, DNS çözümlemesini, Discord API erişimini ve
güncelleme sunucusunu ayrı ayrı gösterir. Sorun olduğunda veya UDP yedeği
kullanıldığında sağlayıcı sonuçları **Kayıtlar** bölümüne yazılır. **Kayıtları kopyala** son bağlantı ve güncelleme olaylarını panoya alır. Sertifika
hatalarında okunabiliyorsa sertifikayı verenin adı da kayda düşer.

## Bilinen sınırlar

- Yalnızca Discord masaüstü uygulaması içindir; tarayıcıdaki Discord'u
  etkilemez.
- Operatörün engelleme yöntemi değişirse bölme yöntemi işe yaramayabilir.

## Derleme (geliştiriciler için)

Windows’ta bağımlılıkları kurup taşınabilir uygulamayı derle.

```powershell
npm install
npm run build
```

Çıktı `target/release/kopru.exe` dosyasıdır. Bir Linux geliştirme
ortamından Windows x64 için çapraz derlemek üzere `cargo-xwin`, `clang`
ve `llvm` kurup aşağıdaki komutları çalıştır.

```bash
rustup target add x86_64-pc-windows-msvc
./scripts/build-windows.sh
```

Çekirdek testleri `cargo test --locked -p kopru-core` ile çalıştırılır.
