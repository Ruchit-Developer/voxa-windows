// ExtAudioFile performs sample-rate conversion and channel mixing as it reads.
static atomic_bool cancelImport;
bool import_cancelled(void) {return atomic_load(&cancelImport);}
void *audio_open(const char *path) {
    @autoreleasepool {
        NSURL *url=[NSURL fileURLWithPath:[NSString stringWithUTF8String:path]];
        ExtAudioFileRef file=NULL;
        if (ExtAudioFileOpenURL((__bridge CFURLRef)url,&file)!=noErr) return NULL;
        AudioStreamBasicDescription pcm={16000,kAudioFormatLinearPCM,kAudioFormatFlagIsSignedInteger|kAudioFormatFlagIsPacked,2,1,2,1,16,0};
        if (ExtAudioFileSetProperty(file,kExtAudioFileProperty_ClientDataFormat,sizeof(pcm),&pcm)!=noErr) {
            ExtAudioFileDispose(file);
            return NULL;
        }
        return file;
    }
}
int audio_read(void *file,int16_t *buffer,UInt32 count) {
    AudioBufferList list={1,{{1,count*2,buffer}}};
    UInt32 frames=MIN(count,32768);
    return ExtAudioFileRead(file,&frames,&list)==noErr ? (int)frames : -1;
}
void audio_close(void *file) { if (file) ExtAudioFileDispose(file); }

uint64_t disk_available(const char *path) {
    @autoreleasepool {
        NSDictionary *attrs=[NSFileManager.defaultManager attributesOfFileSystemForPath:
            [NSString stringWithUTF8String:path] error:NULL];
        return [attrs[NSFileSystemFreeSize] unsignedLongLongValue];
    }
}
