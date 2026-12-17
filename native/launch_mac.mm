#import <AppKit/AppKit.h>
#import <Foundation/Foundation.h>

// Resolve an installed .app only. No shell expansion, focus changes, or open
// panels. Results are positive PIDs, 0 for absence or a negative status code.
extern "C" int pilot_background_application(const char *file, bool launch) {
    @autoreleasepool {
        if (!file) return -1;
        NSString *path = [[NSString stringWithUTF8String:file] stringByStandardizingPath];
        if (!path.isAbsolutePath || ![path.pathExtension isEqualToString:@"app"]) return -1;
        NSURL *url = [NSURL fileURLWithPath:path isDirectory:YES];
        NSString *identifier = [NSBundle bundleWithURL:url].bundleIdentifier;
        if (!identifier.length) return -1;
        if (!launch) {
            for (NSRunningApplication *app in [NSRunningApplication runningApplicationsWithBundleIdentifier:identifier]) {
                if (!app.terminated && [app.bundleURL.URLByResolvingSymlinksInPath.path isEqualToString:url.URLByResolvingSymlinksInPath.path]) {
                    return app.processIdentifier;
                }
            }
            return 0;
        }
        NSWorkspaceOpenConfiguration *cfg = [NSWorkspaceOpenConfiguration configuration];
        cfg.activates = NO;
        cfg.addsToRecentItems = NO;
        cfg.createsNewApplicationInstance = NO;
        cfg.promptsUserIfNeeded = NO;
        dispatch_semaphore_t finished = dispatch_semaphore_create(0);
        __block int result = -2;
        [[NSWorkspace sharedWorkspace] openApplicationAtURL:url configuration:cfg
            completionHandler:^(NSRunningApplication *app, NSError *error) {
                if (!error && app && !app.terminated && [app.bundleIdentifier isEqualToString:identifier]) {
                    result = app.processIdentifier;
                }
                dispatch_semaphore_signal(finished);
            }];
        if (dispatch_semaphore_wait(finished,dispatch_time(DISPATCH_TIME_NOW,12*NSEC_PER_SEC))) return -3;
        return result;
    }
}

#import <ApplicationServices/ApplicationServices.h>

// Only Pilot's brand-new blank documents enter this path. Never run a
// filename as a command, pick a default handler, or activate another app.
static NSString *cp_editor(NSInteger type) {
    switch(type){
        case 1:return @"com.apple.TextEdit";
        case 2:return @"com.microsoft.Excel";
        default:return nil;
    }
}
extern "C" int cp_open_blank(const char *file,int type) {
    @autoreleasepool {
        NSString *identifier=cp_editor(type);
        if(!file || !identifier)return -1;
        NSString *path=[NSString stringWithUTF8String:file];
        if(!path.isAbsolutePath || ![path.pathExtension isEqualToString:type==1 ? @"txt":@"xlsx"])return -1;
        NSURL *source=[NSURL fileURLWithPath:path isDirectory:NO];
        if(![source.URLByResolvingSymlinksInPath.path isEqualToString:path])return -1;
        NSWorkspace *space=NSWorkspace.sharedWorkspace;
        NSURL *app=[space URLForApplicationWithBundleIdentifier:identifier];
        if(!app || ![[NSBundle bundleWithURL:app].bundleIdentifier isEqualToString:identifier])return -1;
        if(type==1 && ![app.URLByResolvingSymlinksInPath.path isEqualToString:@"/System/Applications/TextEdit.app"])return -1;
        NSWorkspaceOpenConfiguration *cfg = [NSWorkspaceOpenConfiguration configuration];
        cfg.activates=NO;
        cfg.addsToRecentItems=NO;
        cfg.promptsUserIfNeeded=NO;
        cfg.createsNewApplicationInstance=NO;
        dispatch_semaphore_t finished=dispatch_semaphore_create(0);
        __block int result=-2;
        [space openURLs:@[source] withApplicationAtURL:app configuration:cfg completionHandler:^(NSRunningApplication *running,NSError *e){
            if(!e && running && !running.terminated && [running.bundleIdentifier isEqualToString:identifier]
                && [running.bundleURL.URLByResolvingSymlinksInPath.path isEqualToString:app.URLByResolvingSymlinksInPath.path]){
                result=running.processIdentifier;
            }
            dispatch_semaphore_signal(finished);
        }];
        if(dispatch_semaphore_wait(finished,dispatch_time(DISPATCH_TIME_NOW,5*NSEC_PER_SEC)))return -3;
        return result;
    }
}
// AXDocument can be a URL object, an absolute POSIX path or a file URL
// string. A title by itself is never authority to edit a window.
extern "C" bool cp_document_matches(AXUIElementRef window,int pid,const char *file,int type) {
    @autoreleasepool {
        if(!window || !file || !cp_editor(type))return false;
        pid_t owner=0;
        if(AXUIElementGetPid(window,&owner)!=kAXErrorSuccess || owner!=pid)return false;
        if(![[NSRunningApplication runningApplicationWithProcessIdentifier:pid].bundleIdentifier isEqualToString:cp_editor(type)])return false;
        CFTypeRef obj=nullptr;
        if(AXUIElementCopyAttributeValue(window,kAXDocumentAttribute,&obj)!=kAXErrorSuccess || !obj)return false;
        id raw=CFBridgingRelease(obj);
        NSURL *url=nil;
        if([raw isKindOfClass:NSURL.class])url=(NSURL*)raw;
        else if([raw isKindOfClass:NSString.class]){
            NSString *s=(NSString*)raw;
            url=s.isAbsolutePath ? [NSURL fileURLWithPath:s]:[NSURL URLWithString:s];
        }
        return url.isFileURL && [url.URLByStandardizingPath.path isEqualToString:[NSString stringWithUTF8String:file]];
    }
}
