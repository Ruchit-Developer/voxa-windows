#import <CoreML/CoreML.h>

// Only the serial model worker owns this instance. Never retain a prediction
// or any transcript after returning to Rust.
static MLModel *tagger;

bool tagger_load(const char *path) {
    @autoreleasepool {
        NSURL *url = [NSURL fileURLWithPath:[NSString stringWithUTF8String:path]];
        MLModelConfiguration *config = [MLModelConfiguration new];
        config.computeUnits = MLComputeUnitsCPUOnly;
        NSError *error = nil;
        tagger = [MLModel modelWithContentsOfURL:url configuration:config error:&error];
        if (!tagger) NSLog(@"Voxa cleanup load failed (%ld)", (long)error.code);
        return tagger != nil;
    }
}

// Pack the five heads into one row per token, respecting Core ML strides.
bool tagger_predict(const int32_t *tokens, size_t count, float *output) {
    @autoreleasepool {
        if (!tagger || !count || count>512) return false;
        NSArray *shape = @[@1,@(count)];
        MLMultiArray *ids = [[MLMultiArray alloc] initWithShape:shape dataType:MLMultiArrayDataTypeInt32 error:NULL];
        MLMultiArray *mask = [[MLMultiArray alloc] initWithShape:shape dataType:MLMultiArrayDataTypeInt32 error:NULL];
        if (!ids || !mask) return false;
        for (size_t i=0;i<count;i++) {
            ids[i] = @(tokens[i]);
            mask[i] = @1;
        }
        MLDictionaryFeatureProvider *input = [[MLDictionaryFeatureProvider alloc]
            initWithDictionary:@{@"input_ids":ids, @"attention_mask":mask} error:NULL];
        if (!input) return false;
        id<MLFeatureProvider> result = [tagger predictionFromFeatures:input error:NULL];
        NSArray *names = @[@"action_logits",@"left_punct_proj",@"right_punct_proj",@"case_logits",@"span_logits"];
        const size_t widths[] = {15,64,64,4,11};
        size_t offset = 0;
        for (NSUInteger h=0; h<names.count; h++) {
            MLMultiArray *a = [result featureValueForName:names[h]].multiArrayValue;
            if (a.dataType!=MLMultiArrayDataTypeFloat32 ||
                ![a.shape isEqual:@[@1,@(count),@(widths[h])]]) return false;
            const float *data = a.dataPointer;
            NSUInteger row = a.strides[1].unsignedIntegerValue, col = a.strides[2].unsignedIntegerValue;
            for (size_t i=0;i<count;i++)
                for (size_t j=0;j<widths[h];j++)
                    output[i*158+offset+j] = data[i*row+j*col];
            offset += widths[h];
        }
        return true;
    }
}
