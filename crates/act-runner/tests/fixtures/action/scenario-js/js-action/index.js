const fs = require('fs');
const greeting = process.env.INPUT_GREETING;
console.log(`js-main greeting=${greeting} step=${process.env.STEP_VAR} path=${process.env.GITHUB_ACTION_PATH}`);
fs.appendFileSync(process.env.GITHUB_OUTPUT, `value=${greeting}-js\n`);
fs.appendFileSync(process.env.GITHUB_STATE, 'name=state value\n');
fs.appendFileSync(process.env.GITHUB_ENV, 'JS_ENV=from-js\n');
