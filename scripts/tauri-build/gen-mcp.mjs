// Generate the on-device catalog at build time. No JavaScript runtime is
// required to list or serve tools in the installed desktop application.
import {createRequire} from 'node:module'
import {writeFileSync,readFileSync} from 'node:fs'
const fromCore = createRequire(new URL('../../packages/core/package.json',import.meta.url))
const {buildLandedCatalog,toolInfo} = fromCore('./dist/modules/mcp/catalog.js')
const {createCoreTools} = fromCore('./dist/modules/mcp/tools/core.js')
const {createMiscTools} = fromCore('./dist/modules/mcp/tools/misc.js')
const z = fromCore('zod')
// Handler closures are never called. This generator consumes definitions only.
const {tools} = buildLandedCatalog({core:createCoreTools({}), misc:createMiscTools({})})
const entries = tools.map(t => {
  const inputSchema=z.toJSONSchema(z.strictObject(t.inputSchema),{io:'input',target:'draft-7',unrepresentable:'any'})
  return {...toolInfo(t),annotations:t.annotations,inputSchema}
})
entries.sort((a,b)=>a.name<b.name?-1:a.name>b.name?1:0)
const file=new URL('../../native/src/services/tools.json',import.meta.url)
const rendered='[\n'+entries.map(entry=>JSON.stringify(entry)).join(',\n')+'\n]'
if (!entries.length || entries.length!==new Set(entries.map(t=>t.name)).size) {
  throw new Error('Empty or duplicate MCP definitions')
}
if(process.argv.includes('--check')){
  if(readFileSync(file,'utf8').replaceAll('\r\n','\n')!==rendered){
    throw new Error('MCP definitions changed. Run pnpm run generate:mcp and review the catalog.')
  }
  console.log('Verified '+entries.length+' MCP tool contracts')
}else{
  writeFileSync(file,rendered)
  console.log('Generated '+entries.length+' MCP tool contracts')
}
