// Build just the real guest bridge against simulated Mac services. This
// translation unit cannot contact the user's Keychain through SecItem APIs.
#import <Contacts/Contacts.h>
#import <Foundation/Foundation.h>
#import <Security/Security.h>
#import <LocalAuthentication/LocalAuthentication.h>
#include <assert.h>
#include <string.h>

static int calls;
static OSStatus response;
static void check(CFDictionaryRef ref) {
    NSDictionary *query = (__bridge NSDictionary *)ref;
    LAContext *context = query[(__bridge id)kSecUseAuthenticationContext];
    assert([context isKindOfClass:LAContext.class] && context.interactionNotAllowed);
    assert([query[(__bridge id)kSecAttrService] isEqual:@"org.synthesiswork.calendar.guest-search"]);
    assert(query[(__bridge id)kSecAttrAccount]);
    ++calls;
}
static OSStatus readFixture(CFDictionaryRef query, CFTypeRef *out) {
    check(query);
    if (out && response == errSecSuccess) {
        *out = CFBridgingRetain([@"sample" dataUsingEncoding:NSUTF8StringEncoding]);
    }
    return response;
}
static OSStatus addFixture(CFDictionaryRef query, CFTypeRef *out) {
    check(query);
    assert(!out && CFDictionaryContainsKey(query, kSecValueData));
    return response;
}
static OSStatus replaceFixture(CFDictionaryRef query, CFDictionaryRef attrs) {
    check(query);
    assert(CFDictionaryContainsKey(attrs, kSecValueData));
    return response;
}
static OSStatus deleteFixture(CFDictionaryRef query) {
    check(query);
    return response;
}
#define SecItemCopyMatching readFixture
#define SecItemAdd addFixture
#define SecItemUpdate replaceFixture
#define SecItemDelete deleteFixture
#import "../crates/desktop/src/guest_contacts.m"

#define SAMPLE "1111111111111111111111111111111111111111111111111111111111111111/"
int main(void) {
    @autoreleasepool {
        const char *current = SAMPLE "current";
        const char *chunk = SAMPLE "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee/0";
        const char *service = "org.synthesiswork.calendar.guest-search";
        unsigned char bytes[16] = "sample";
        const OSStatus statuses[] = {errSecSuccess, errSecInteractionNotAllowed, errSecAuthFailed,
                                     errSecUserCanceled, errSecItemNotFound, errSecParam};
        for (int operation = GuestProbe; operation <= GuestDelete; ++operation) {
            const char *key = (operation == GuestAdd || operation == GuestDelete) ? chunk : current;
            for (size_t i = 0; i < sizeof(statuses) / sizeof(*statuses); ++i) {
                response = statuses[i];
                int before = calls;
                int actual = scs_guest_item(service, key, operation, bytes, 6, bytes, sizeof(bytes));
                assert(calls == before + 1);
                if (i == 0) assert(actual == (operation == GuestRead ? 6 : 0));
                else if (i <= 3) assert(actual == -2);
                else if (i == 4) assert(actual == (operation == GuestDelete ? 0 : -1));
                else assert(actual == -3);
            }
        }
        int before = calls;
        assert(scs_guest_item(service,current,GuestDelete,NULL,0,NULL,0) == -3);
        assert(scs_guest_item(service,chunk,GuestReplace,bytes,6,NULL,0) == -3);
        assert(scs_guest_item("other",chunk,GuestAdd,bytes,6,NULL,0) == -3);
        assert(scs_guest_item(service,"wrong",GuestRead,NULL,0,bytes,sizeof(bytes)) == -3);
        assert(before == calls);
        printf("%d noninteractive simulated operations, 4 invalid requests refused\n", calls);
    }
    return 0;
}
