// Search on a background thread. Only matching name/address pairs leave Contacts.
#ifndef SCS_STORE
#import <Contacts/Contacts.h>
#endif
#import <Foundation/Foundation.h>
#import <Security/Security.h>
#import <LocalAuthentication/LocalAuthentication.h>
#ifdef SCS_STORE
#define GUEST_SERVICE @"org.synthesiswork.SynthesisCalendar.mac.guest-search"
#else
#define GUEST_SERVICE @"org.synthesiswork.calendar.guest-search"
#endif

// Neither a focus check nor a search may request authentication UI. Restrict
// writes to new chunks, their cleanup, and an existing grant's pointer.
enum GuestOp { GuestProbe, GuestRead, GuestAdd, GuestReplace, GuestDelete };

static int guestStatus(OSStatus rc) {
    if (rc == errSecSuccess) return 0;
    if (rc == errSecItemNotFound) return -1;
    if (rc == errSecInteractionNotAllowed || rc == errSecAuthFailed || rc == errSecUserCanceled)
        return -2;
    return -3;
}

int scs_guest_item(const char *service, const char *account, int op, const unsigned char *input,
                   size_t length, unsigned char *out, size_t capacity) {
    @autoreleasepool {
        if (!service || !account || op < GuestProbe || op > GuestDelete) return -3;
        NSString *name = [NSString stringWithUTF8String:service];
        NSString *item = [NSString stringWithUTF8String:account];
        if (![name isEqualToString:GUEST_SERVICE] || !item.length) return -3;
        NSArray<NSString *> *parts = [item componentsSeparatedByString:@"/"];
        if (parts.firstObject.length != 64 ||
            [parts.firstObject rangeOfCharacterFromSet:
              [[NSCharacterSet characterSetWithCharactersInString:@"0123456789abcdef"] invertedSet]].location != NSNotFound)
            return -3;
        BOOL pointer = parts.count == 2 && [parts[1] isEqualToString:@"current"];
        BOOL chunk = parts.count == 3 && [[NSUUID alloc] initWithUUIDString:parts[1]] &&
                     parts[2].length && parts[2].length <= 3 &&
                     [parts[2] rangeOfCharacterFromSet:
                       [[NSCharacterSet characterSetWithCharactersInString:@"0123456789"] invertedSet]].location == NSNotFound &&
                     [parts[2] integerValue] < 256;
        if ((!pointer && !chunk) || (op == GuestReplace && !pointer) ||
            ((op == GuestAdd || op == GuestDelete) && !chunk)) return -3;

        LAContext *context = [LAContext new];
        context.interactionNotAllowed = YES;
        if (!context.interactionNotAllowed) return -2;
        NSMutableDictionary *query = [@{
            (__bridge id)kSecClass: (__bridge id)kSecClassGenericPassword,
            (__bridge id)kSecAttrService: name,
            (__bridge id)kSecAttrAccount: item,
            (__bridge id)kSecUseAuthenticationContext: context
        } mutableCopy];
        if (op == GuestAdd || op == GuestReplace) {
            if (!input || length == 0 || length > 1600) return -3;
            NSDictionary *value = @{(__bridge id)kSecValueData: [NSData dataWithBytes:input length:length]};
            if (op == GuestAdd) {
                [query addEntriesFromDictionary:value];
                return guestStatus(SecItemAdd((__bridge CFDictionaryRef)query, NULL));
            }
            return guestStatus(SecItemUpdate((__bridge CFDictionaryRef)query, (__bridge CFDictionaryRef)value));
        }
        if (op == GuestDelete) {
            OSStatus rc = SecItemDelete((__bridge CFDictionaryRef)query);
            return rc == errSecItemNotFound ? 0 : guestStatus(rc);
        }
        query[(__bridge id)kSecMatchLimit] = (__bridge id)kSecMatchLimitOne;
        if (op == GuestRead) {
            if (!out || capacity == 0) return -3;
            query[(__bridge id)kSecReturnData] = @YES;
        }
        CFTypeRef result = NULL;
        OSStatus rc = SecItemCopyMatching((__bridge CFDictionaryRef)query, op == GuestRead ? &result : NULL);
        id data = CFBridgingRelease(result);
        if (rc != errSecSuccess || op == GuestProbe) return guestStatus(rc);
        if (![data isKindOfClass:[NSData class]]) return -3;
        NSUInteger len = [(NSData *)data length];
        if (len == 0 || len > capacity || len > INT_MAX) return -3;
        [(NSData *)data getBytes:out length:len];
        return (int)len;
    }
}

#ifndef SCS_STORE
static int permission(void) {
    CNAuthorizationStatus state = [CNContactStore authorizationStatusForEntityType:CNEntityTypeContacts];
    if (state == CNAuthorizationStatusNotDetermined) return 1;
    if (state == CNAuthorizationStatusAuthorized) return 0;
    return 2;
}

// The caller supplies a synchronous, bounded output buffer. No contacts are cached.
int scs_guest_contacts(const char *fragment, int request, unsigned char *buffer, size_t capacity) {
    @autoreleasepool {
        if (![[NSBundle mainBundle] objectForInfoDictionaryKey:@"NSContactsUsageDescription"]) return -3;
        int status = permission();
        if (status == 1 && request) {
            CNContactStore *store = [CNContactStore new];
            dispatch_semaphore_t done = dispatch_semaphore_create(0);
            [store requestAccessForEntityType:CNEntityTypeContacts completionHandler:^(BOOL allowed, NSError *error) {
                (void)allowed;
                (void)error;
                dispatch_semaphore_signal(done);
            }];
            if (dispatch_semaphore_wait(done, dispatch_time(DISPATCH_TIME_NOW, 120 * NSEC_PER_SEC))) return -3;
            status = permission();
        }
        if (status) return -status;
        if (!fragment || !*fragment) return 0;
        NSString *needle = [NSString stringWithUTF8String:fragment];
        if (!needle || !buffer) return -3;
        NSArray *fields = @[CNContactGivenNameKey, CNContactMiddleNameKey, CNContactFamilyNameKey,
                            CNContactNicknameKey, CNContactOrganizationNameKey, CNContactEmailAddressesKey];
        CNContactFetchRequest *fetch = [[CNContactFetchRequest alloc] initWithKeysToFetch:fields];
        fetch.unifyResults = YES;
        CNContactStore *store = [CNContactStore new];
        NSMutableArray *matches = [NSMutableArray new];
        NSArray *terms = [needle componentsSeparatedByCharactersInSet:NSCharacterSet.whitespaceCharacterSet];
        NSError *error = nil;
        BOOL success = [store enumerateContactsWithFetchRequest:fetch error:&error usingBlock:^(CNContact *c, BOOL *stop) {
            @autoreleasepool {
                NSMutableArray *words = [NSMutableArray new];
                for (NSString *part in @[c.givenName,c.middleName,c.familyName]) {
                    if (part.length) [words addObject:part];
                }
                NSString *name = words.count ? [words componentsJoinedByString:@" "] : (c.nickname.length ? c.nickname : c.organizationName);
                for (CNLabeledValue<NSString *> *entry in c.emailAddresses) {
                    NSString *email = entry.value;
                    if (!email.length || email.length > 254 || name.length > 256) continue;
                    NSString *text = [NSString stringWithFormat:@"%@ %@ %@", name, c.nickname, email];
                    BOOL hit = YES;
                    for (NSString *word in terms) {
                        if (word.length && ![text localizedStandardContainsString:word]) { hit = NO; break; }
                    }
                    if (hit) [matches addObject:@{@"name": name, @"email": email}];
                    if (matches.count >= 50) { *stop = YES; break; }
                }
            }
        }];
        if (!success || error) return -3;
        NSData *json = [NSJSONSerialization dataWithJSONObject:matches options:0 error:&error];
        if (!json || error || json.length > capacity) return -3;
        [json getBytes:buffer length:json.length];
        return (int)json.length;
    }
}
#endif
