// Native Excel object model via typed Apple events. No interpreter, global keyboard,
// pasteboard or activation. All writes address a specific workbook and worksheet.
#import <Cocoa/Cocoa.h>
#import <ApplicationServices/ApplicationServices.h>

namespace {
using Desc = NSAppleEventDescriptor;
static Desc* spec(OSType kind, Desc* parent, OSType form, Desc* value) {
    Desc* rec=[Desc recordDescriptor];
    [rec setDescriptor:[Desc descriptorWithTypeCode:kind] forKeyword:keyAEDesiredClass];
    [rec setDescriptor:parent?:[Desc nullDescriptor] forKeyword:keyAEContainer];
    [rec setDescriptor:[Desc descriptorWithEnumCode:form] forKeyword:keyAEKeyForm];
    [rec setDescriptor:value forKeyword:keyAEKeyData];
    return [rec coerceToDescriptorType:typeObjectSpecifier];
}
static Desc* prop(Desc* parent,OSType kind) {
    return spec(typeProperty,parent,formPropertyID,[Desc descriptorWithTypeCode:kind]);
}
static Desc* named(OSType kind,Desc* parent,NSString* name) {
    return spec(kind,parent,formName,[Desc descriptorWithString:name]);
}
static Desc* event(int pid,OSType suite,OSType verb,Desc* obj) {
    Desc* ev=[Desc appleEventWithEventClass:suite eventID:verb targetDescriptor:[Desc descriptorWithProcessIdentifier:pid]
        returnID:kAutoGenerateReturnID transactionID:kAnyTransactionID];
    if(obj) [ev setParamDescriptor:obj forKeyword:keyDirectObject];
    return ev;
}
static Desc* send(Desc* ev,int* error) {
    if(*error!=0)return nil;
    NSError* err=nil;
    Desc* answer=[ev sendEventWithOptions:NSAppleEventSendWaitForReply|NSAppleEventSendNeverInteract timeout:2 error:&err];
    *error=err?(int)err.code:answer?[answer paramDescriptorForKeyword:keyErrorNumber].int32Value:-1;
    return [answer paramDescriptorForKeyword:keyDirectObject];
}
static Desc* get(int pid,Desc* obj,int* error){return send(event(pid,'core','getd',obj),error);}
static void put(int pid,Desc* obj,Desc* val,int* error){
    Desc* ev=event(pid,'core','setd',obj);
    [ev setParamDescriptor:val forKeyword:keyAEData];
    send(ev,error);
}
static Desc* real(double n){return [Desc descriptorWithDescriptorType:typeIEEE64BitFloatingPoint bytes:&n length:sizeof(n)];}
static Desc* color(int rgb){
    Desc* a=[Desc listDescriptor];
    for(int j=0;j<3;j++) [a insertDescriptor:[Desc descriptorWithInt32:(rgb>>(16-8*j))&255] atIndex:j+1];
    return a;
}
static Desc* range(NSString* book,NSString* addr){
    return named('X117',spec('XwSH',named('X141',nil,book),formAbsolutePosition,[Desc descriptorWithInt32:1]),addr);
}
}

static int authorized(int pid) {
    NSRunningApplication *app=[NSRunningApplication runningApplicationWithProcessIdentifier:pid];
    if(![app.bundleIdentifier isEqualToString:@"com.microsoft.Excel"])return -600;
    Desc *target=[Desc descriptorWithProcessIdentifier:pid];
    return AEDeterminePermissionToAutomateTarget(target.aeDesc,typeWildCard,typeWildCard,false);
}
extern "C" int pilot_excel_pid(void) {
    @autoreleasepool {
        NSArray *apps=[NSRunningApplication runningApplicationsWithBundleIdentifier:@"com.microsoft.Excel"];
        if(apps.count!=1)return 0;
        return ((NSRunningApplication *)apps.firstObject).processIdentifier;
    }
}
extern "C" int pilot_excel_ready(int pid) {
    @autoreleasepool { return authorized(pid); }
}
// Narrow, non-interactive operations. Errors and readback mismatches are distinct.
// The caller creates and pins the new workbook, checks for cancellation between
// calls, and supplies a fresh export path, never an existing file.
extern "C" int pilot_excel_grid(int pid,const char* title,const char *address,
                                 int op,int rgb,const char* output) {
    @autoreleasepool {
        @try {
            if(!title || !address)return -50;
            NSString* book=@(title);
            Desc* wb=named('X141',nil,book);
            int err=0;
            auto cells=range(book,@(address));
            switch(op){
                case 0: {
                    put(pid,prop(cells,'1536'),real(1.83),&err);
                    if(err)return err;
                    auto first=range(book,@"A1");
                    int width=get(pid,prop(first,'pwid'),&err).int32Value;
                    int height=get(pid,prop(first,'hght'),&err).int32Value;
                    if(err)return err;
                    if(width==16 && height!=16){
                        put(pid,prop(cells,'1611'),real(16),&err);
                        height=get(pid,prop(first,'hght'),&err).int32Value;
                    }
                    return err?err:(width==16 && height==16)?0:-7101;
                }
                case 1: {
                    put(pid,prop(prop(cells,'XitO'),'colr'),color(rgb),&err);
                    if(err)return err;
                    // Verify a witness from the submitted group. Rust checks all cells via SCK.
                    NSString* first=[@(address) componentsSeparatedByCharactersInSet:
                        [NSCharacterSet characterSetWithCharactersInString:@":,"]].firstObject;
                    Desc* actual=get(pid,prop(prop(range(book,first),'XitO'),'colr'),&err);
                    if(err)return err;
                    if(actual.numberOfItems!=3)return -7102;
                    for(int j=0;j<3;j++)
                        if([actual descriptorAtIndex:j+1].int32Value!=((rgb>>(16-8*j))&255))return -7102;
                    return 0;
                }
                case 2: {
                    if(!output || ![@(output) isAbsolutePath] || [[NSFileManager defaultManager] fileExistsAtPath:@(output)])return -48;
                    Desc* ev=event(pid,'smXL','xSwA',wb);
                    [ev setParamDescriptor:[Desc descriptorWithString:@(output)] forKeyword:'5016'];
                    [ev setParamDescriptor:[Desc descriptorWithEnumCode:0x02bc0033] forKeyword:'1813'];
                    send(ev,&err);
                    return err;
                }
                case 3: {
                    // Save only this pinned workbook back to its newly
                    // created path. No Save As dialog or active-workbook fallback.
                    if(!output || ![@(output) isAbsolutePath])return -50;
                    NSString *full=get(pid,prop(wb,'1773'),&err).stringValue;
                    if(err)return err;
                    if(![full isEqualToString:@(output)])return -7104;
                    send(event(pid,'core','save',wb),&err);
                    return err;
                }
                default:return -50;
            }
        } @catch(NSException *){return -7103;}
    }
}

// Check existing permission only. Never prompt in response to a partial utterance.
extern "C" int cp_excel_permission(bool ask) {
    @autoreleasepool {
        NSString *bundle=@"com.microsoft.Excel";
        NSURL *app=[NSWorkspace.sharedWorkspace URLForApplicationWithBundleIdentifier:bundle];
        if(!app)return -1;
        int pid=pilot_excel_pid();
        Desc *target=pid>0 ? [Desc descriptorWithProcessIdentifier:pid]:[Desc descriptorWithBundleIdentifier:bundle];
        return AEDeterminePermissionToAutomateTarget(target.aeDesc,typeWildCard,typeWildCard,ask);
    }
}
