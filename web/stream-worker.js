'use strict';

// gpt-tokenizer 3.4.0, MIT. Count literal text, including examples of special tokens.
importScripts('/vendor/o200k_base.js');
const options = {disallowedSpecial: new Set()};
self.onmessage = ({data}) => {
  const tokens = self.GPTTokenizer_o200k_base.countTokens(data.text, options);
  self.postMessage({id: data.id, tokens});
};
