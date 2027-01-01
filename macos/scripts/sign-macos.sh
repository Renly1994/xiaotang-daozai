#!/bin/bash
# 默认仅供本地构建。发布者显式指定 DAOZAI_SIGNING_IDENTITY=local 时跨版本复用同一证书。
# 自签名可以提供稳定的代码身份，应用仍需另行申请 Developer ID 与 Apple 公证。
set -euo pipefail
app="${1:?请传入待签名的岛仔 .app 路径}"
case "${DAOZAI_SIGNING_IDENTITY:-adhoc}" in
    adhoc)
        /usr/bin/codesign --force --sign - "$app"
        exec /usr/bin/codesign --verify --deep --strict "$app"
        ;;
    local) ;;
    *) echo "未知的 DAOZAI_SIGNING_IDENTITY" >&2; exit 1 ;;
esac

bundle_id="com.renly.daozai"
[[ "$(/usr/bin/plutil -extract CFBundleIdentifier raw "$app/Contents/Info.plist")" == "$bundle_id" ]] ||
    { echo "此签名身份仅供岛仔使用" >&2; exit 1; }

umask 077
dir="$HOME/Library/Application Support/Daozai Release Signing"
cert="$dir/certificate.der"
key="$dir/private.key"
if [[ ! -e "$dir" ]]; then
    echo "==> 首次创建岛仔发布身份，请妥善保管并备份签名目录"
    mkdir "$dir"
    /usr/bin/openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:3072 -outform DER -out "$key"
    /usr/bin/openssl req -new -x509 -keyform DER -key "$key" -outform DER -out "$cert" \
        -days 3650 -sha256 -subj '/CN=Daozai macOS Release/' \
        -addext 'basicConstraints=critical,CA:FALSE' -addext 'keyUsage=critical,digitalSignature' \
        -addext 'extendedKeyUsage=critical,codeSigning'
fi
# 缺失或异常时停止打包，避免部分文件损坏导致无声换证。
for file in "$dir" "$cert" "$key"; do
    if [[ -L "$file" || ! -O "$file" || "$(/usr/bin/stat -f '%Lp' "$file")" != [67]00 ]]; then
        echo "签名目录不完整或权限异常，请检查发布身份和备份" >&2
        exit 1
    fi
done
/usr/bin/openssl x509 -inform DER -in "$cert" -checkend 0 -noout

# 只在打包机调用 Security.framework 的签名接口，密钥只在内存中加载。
# 不创建、导入或切换系统钥匙串。签名助手不放入 .app。
temp="$(mktemp -d "${TMPDIR:-/tmp}/daozai-signer.XXXXXXXX")"
trap 'if [[ -f "$temp/sign" ]]; then unlink "$temp/sign"; fi; rmdir "$temp"' EXIT
/usr/bin/clang -x objective-c - -framework Foundation -framework Security -o "$temp/sign" <<'OBJC'
#import <Foundation/Foundation.h>
#import <Security/Security.h>

// 构建机专用 SPI，若 SDK 不提供相应符号，编译失败即停止发布。
extern const CFStringRef kSecCodeSignerIdentity;
extern OSStatus SecCodeSignerCreate(CFDictionaryRef, SecCSFlags, CFTypeRef *);
extern OSStatus SecCodeSignerAddSignature(CFTypeRef, SecStaticCodeRef, SecCSFlags);

int main(int argc, char **argv) {
    @autoreleasepool {
        if (argc != 4) return 1;
        NSData *certBytes = [NSData dataWithContentsOfFile:@(argv[2])];
        NSData *keyBytes = [NSData dataWithContentsOfFile:@(argv[3])];
        if (!certBytes || !keyBytes) return 1;
        SecCertificateRef cert = SecCertificateCreateWithData(NULL, (CFDataRef)certBytes);
        NSDictionary *attrs = @{ (id)kSecAttrKeyType: (id)kSecAttrKeyTypeRSA,
                                 (id)kSecAttrKeyClass: (id)kSecAttrKeyClassPrivate };
        SecKeyRef key = SecKeyCreateWithData((CFDataRef)keyBytes, (CFDictionaryRef)attrs, NULL);
        SecIdentityRef identity = cert && key ? SecIdentityCreate(NULL, cert, key) : NULL;
        if (!identity) {
            fprintf(stderr, "无法读取匹配的岛仔签名证书和私钥\n");
            return 1;
        }
        NSURL *url = [NSURL fileURLWithPath:@(argv[1])];
        SecStaticCodeRef code = NULL;
        CFTypeRef signer = NULL;
        NSDictionary *options = @{ (id)kSecCodeSignerIdentity: (id)identity };
        OSStatus status = SecStaticCodeCreateWithPath((CFURLRef)url, kSecCSDefaultFlags, &code);
        if (!status) status = SecCodeSignerCreate((CFDictionaryRef)options, kSecCSDefaultFlags, &signer);
        if (!status) status = SecCodeSignerAddSignature(signer, code, kSecCSDefaultFlags);
        if (status) {
            NSLog(@"签名失败 (%d) %@", status, SecCopyErrorMessageString(status, NULL));
            return 1;
        }
        return 0;
    }
}
OBJC
"$temp/sign" "$app" "$cert" "$key"
leaf="$(/usr/bin/shasum -a 1 "$cert" | cut -d' ' -f1)"
/usr/bin/codesign --verify --deep --strict -R="identifier \"$bundle_id\" and certificate leaf = H\"$leaf\"" "$app"
