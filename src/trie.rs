use std::collections::HashMap;

/// Prefix trie.
pub struct Trie {
    root: TrieNode,
}

pub struct TrieNode {
    children: HashMap<char, TrieNode>,
    is_word: bool,
    is_end: bool,
}

impl Trie {
    pub fn new() -> Self {
        Self {
            root: TrieNode { children: HashMap::new(), is_word: false, is_end: false },
        }
    }

    pub fn find(&self, word: &str) -> Option<&TrieNode> {
        let mut ancestor = &self.root;
        for c in word.chars() {
            ancestor = ancestor.children.get(&c)?;
        }
        Some(ancestor)
    }

    pub fn insert(&mut self, word: &str) -> bool {
        let mut predecessor = &mut self.root;
        let mut end = false;
        for c in word.chars() {
            predecessor = predecessor.children.entry(c).or_insert_with(|| TrieNode {
                children: HashMap::new(),
                is_word: false,
                is_end: false,
            });
            end = predecessor.is_end;
            predecessor.is_end = false;
        }
        predecessor.is_end = true;
        predecessor.is_word = true;
        !end
    }
}

/// Collect all words under an `Option<&TrieNode>`.
pub trait OpTN {
    fn get_all_words(&self) -> Vec<String>;
}

impl OpTN for Option<&TrieNode> {
    fn get_all_words(&self) -> Vec<String> {
        fn walk(node: &TrieNode, branch: &mut Vec<char>, words: &mut Vec<String>) {
            if node.is_word {
                words.push(branch.iter().collect());
            }
            for (ch, child) in &node.children {
                branch.push(*ch);
                walk(child, branch, words);
                branch.pop();
            }
        }
        let mut ret = Vec::new();
        if let Some(node) = self {
            walk(node, &mut Vec::new(), &mut ret);
        }
        ret
    }
}
