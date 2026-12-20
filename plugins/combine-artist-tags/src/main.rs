fn main() -> Result<(), tagwise_sdk::Error> {
    tagwise_sdk::serve(tagwise_builtins::Builtin::CombineArtistTags)
}
