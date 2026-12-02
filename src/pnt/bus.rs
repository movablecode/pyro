/// Checks if a topic matches a subscription pattern.
/// Supports exact match (`"quote.005930"`), catch-all (`"*"`), and prefix wildcards (`"quote.*"`).
pub fn topic_matches(pattern: &str, topic: &str) -> bool {
    if pattern == "*" || pattern == topic {
        return true;
    }
    if let Some(prefix) = pattern.strip_suffix(".*") {
        return topic == prefix
            || (topic.starts_with(prefix) && topic.as_bytes().get(prefix.len()) == Some(&b'.'));
    }
    if let Some(prefix) = pattern.strip_suffix('*') {
        return topic.starts_with(prefix);
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_topic_matches_wildcards() {
        assert!(topic_matches("*", "anything.here"));
        assert!(topic_matches("quote.005930", "quote.005930"));
        assert!(!topic_matches("quote.005930", "quote.000660"));
        assert!(topic_matches("quote.*", "quote.005930"));
        assert!(topic_matches("quote.*", "quote.us.aapl"));
        assert!(!topic_matches("quote.*", "quotes.aapl"));
        assert!(topic_matches("quote.*", "quote"));
        assert!(topic_matches("net*", "network.up"));
        assert!(!topic_matches("net.up", ""));
    }
}
