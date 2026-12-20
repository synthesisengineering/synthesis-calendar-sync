#import <Foundation/Foundation.h>
#import <ServiceManagement/ServiceManagement.h>

// Only the main app can opt in. Never launch or alter any other job.
int scs_store_service(int action) {
    @autoreleasepool {
        if (@available(macOS 13.0, *)) {
            if (![NSBundle.mainBundle.bundleIdentifier isEqualToString:@"org.synthesiswork.SynthesisCalendar.mac"]) return -1;
            SMAppService *app = SMAppService.mainAppService;
            if (action == 1 && app.status == SMAppServiceStatusNotRegistered &&
                ![app registerAndReturnError:nil]) return -1;
            if (action == 2 && app.status != SMAppServiceStatusNotRegistered &&
                ![app unregisterAndReturnError:nil]) return -1;
            switch (app.status) {
                case SMAppServiceStatusEnabled: return 1;
                case SMAppServiceStatusRequiresApproval: return 2;
                case SMAppServiceStatusNotRegistered: return 0;
                default: return -1;
            }
        }
        return -1;
    }
}
