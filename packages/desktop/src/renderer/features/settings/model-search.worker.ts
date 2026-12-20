import { searchModels, type ModelSearchRequest } from './model-search'

self.onmessage = ({ data }: MessageEvent<ModelSearchRequest>) => {
  self.postMessage(searchModels(data))
}
